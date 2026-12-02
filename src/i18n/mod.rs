//! 多语言支持：简体中文、英语、日语、韩语、法语、俄语。
//!
//! 文案以中文原文为键：界面代码继续写中文常量，渲染前经 [`tr`] 查表替换为当前语言。
//! 未收录的文案回退中文，保证新增界面不会因为漏翻译而空白。

mod dict;

use std::sync::atomic::{AtomicU8, Ordering};

/// 支持的界面语言。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
    Ja,
    Ko,
    Fr,
    Ru,
}

impl Lang {
    pub const ALL: [Lang; 6] = [Lang::Zh, Lang::En, Lang::Ja, Lang::Ko, Lang::Fr, Lang::Ru];

    /// 配置文件中使用的语言代码。
    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh",
            Lang::En => "en",
            Lang::Ja => "ja",
            Lang::Ko => "ko",
            Lang::Fr => "fr",
            Lang::Ru => "ru",
        }
    }

    /// 语言自身的写法（下拉框展示，不随界面语言变化）。
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::Zh => "简体中文",
            Lang::En => "English",
            Lang::Ja => "日本語",
            Lang::Ko => "한국어",
            Lang::Fr => "Français",
            Lang::Ru => "Русский",
        }
    }

    pub fn from_code(code: &str) -> Option<Lang> {
        match code.trim().to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "zh-hans" => Some(Lang::Zh),
            "en" => Some(Lang::En),
            "ja" => Some(Lang::Ja),
            "ko" => Some(Lang::Ko),
            "fr" => Some(Lang::Fr),
            "ru" => Some(Lang::Ru),
            _ => None,
        }
    }

    /// 读取系统显示语言；不支持的语言回退英语。
    #[cfg(windows)]
    pub fn detect_system() -> Lang {
        // SAFETY: 仅查询当前用户的 UI 语言，无参数、无副作用。
        let langid = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
        match langid & 0x3ff {
            0x04 => Lang::Zh,
            0x11 => Lang::Ja,
            0x12 => Lang::Ko,
            0x0c => Lang::Fr,
            0x19 => Lang::Ru,
            0x09 => Lang::En,
            _ => Lang::En,
        }
    }

    #[cfg(not(windows))]
    pub fn detect_system() -> Lang {
        Lang::En
    }
}

const ZH: u8 = 0;
const EN: u8 = 1;
const JA: u8 = 2;
const KO: u8 = 3;
const FR: u8 = 4;
const RU: u8 = 5;

fn to_u8(lang: Lang) -> u8 {
    match lang {
        Lang::Zh => ZH,
        Lang::En => EN,
        Lang::Ja => JA,
        Lang::Ko => KO,
        Lang::Fr => FR,
        Lang::Ru => RU,
    }
}

fn from_u8(v: u8) -> Lang {
    match v {
        EN => Lang::En,
        JA => Lang::Ja,
        KO => Lang::Ko,
        FR => Lang::Fr,
        RU => Lang::Ru,
        _ => Lang::Zh,
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(ZH);

/// 当前界面语言。
pub fn lang() -> Lang {
    from_u8(CURRENT.load(Ordering::Relaxed))
}

/// 切换界面语言（需由调用方在切换后重装字体并重绘）。
pub fn set_lang(lang: Lang) {
    CURRENT.store(to_u8(lang), Ordering::Relaxed);
}

/// 以中文原文为键取当前语言译文；缺译时回退原文。
///
/// 返回值的生命周期与入参一致：常量字面量仍得到 `&'static str`，可直接用于需要
/// 静态生命周期的枚举 `label()`；动态拼接的字符串则借用入参。
pub fn tr(zh: &str) -> &str {
    if lang() == Lang::Zh {
        return zh;
    }
    dict::lookup(lang(), zh).unwrap_or(zh)
}

/// 带 `{}` 占位符的模板翻译：先取译文，再按顺序填入参数。
pub fn trf(zh: &str, args: &[&dyn std::fmt::Display]) -> String {
    let tpl = tr(zh);
    if args.is_empty() {
        return tpl.to_owned();
    }
    let mut out = String::with_capacity(tpl.len() + 16);
    let mut rest = tpl;
    for arg in args {
        match rest.find("{}") {
            Some(pos) => {
                out.push_str(&rest[..pos]);
                out.push_str(&arg.to_string());
                rest = &rest[pos + 2..];
            }
            None => {
                out.push_str(rest);
                rest = "";
                out.push_str(&arg.to_string());
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 测试会改全局状态，串行执行避免互相干扰。
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn with_lang(lang: Lang, f: impl FnOnce()) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = super::lang();
        super::set_lang(lang);
        f();
        super::set_lang(prev);
    }

    #[test]
    fn zh_returns_source_untouched() {
        with_lang(Lang::Zh, || {
            assert_eq!(tr("设置"), "设置");
            assert_eq!(tr("未收录的文案"), "未收录的文案");
        });
    }

    #[test]
    fn unknown_key_falls_back_to_source() {
        with_lang(Lang::En, || {
            assert_eq!(tr("未收录的文案"), "未收录的文案");
        });
    }

    #[test]
    fn trf_substitutes_placeholders_in_order() {
        with_lang(Lang::Zh, || {
            assert_eq!(trf("已隐藏 {} 项", &[&3]), "已隐藏 3 项");
            assert_eq!(trf("{} / {}", &[&"a", &1]), "a / 1");
        });
    }

    #[test]
    fn language_codes_round_trip() {
        for lang in Lang::ALL {
            assert_eq!(Lang::from_code(lang.code()), Some(lang));
        }
    }
}
