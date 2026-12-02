//! 界面层：主题、图标纹理缓存、设置页。

pub mod icons;
pub mod launcher;
pub mod settings;
pub mod theme;
pub mod tokens;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::platform::icons::{rgba_to_color_image, IconJob, IconResponse, IconSender, IconTask};

/// 构造独立视口的 builder，并**强制显式声明窗口是否透明**。
///
/// 教训（eframe 0.37）：子视口若没有调用 [`egui::ViewportBuilder::with_transparent`]，
/// 会**继承根视口的透明设置**。本应用的根视口是桌面叠加层（必须透明），于是任何
/// “应该不透明”的独立窗口一旦漏写，就会被 winit 建成 DWM 玻璃窗口：平时只是略微
/// 透出桌面，一旦点击切换前台、DWM 重新合成，桌面图标/壁纸就会从窗口里一闪而过。
///
/// 因此所有 `show_viewport_immediate/deferred` 都必须用本函数创建 builder：
/// - 不透明窗口传 `false`（设置、文字识别等普通窗口）；
/// - 真正需要玻璃层的窗口传 `true`，并且必须自己铺满可读底色（叠加层、启动台、
///   桌宠、截图与贴图等）。
pub fn viewport_builder(transparent: bool) -> egui::ViewportBuilder {
    egui::ViewportBuilder::default().with_transparent(transparent)
}

/// 启动台预取的一项：纹理键 + 路径 + 磁盘缓存键所需的来源信息。
#[derive(Clone, Debug)]
pub struct LauncherIconItem {
    pub key: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub target: Option<PathBuf>,
    pub icon: Option<(PathBuf, i32)>,
}

/// 图标/缩略图纹理缓存：避免在绘制循环里重复创建纹理，也避免重复请求。
#[derive(Default)]
pub struct TextureCache {
    textures: HashMap<String, egui::TextureHandle>,
    pending: HashSet<String>,
    /// 提取失败记录：键 → 已失败次数 + 下次允许重试的时间。
    ///
    /// 只记一次失败就永久放弃会让一次偶发失败（例如 shell 首次初始化时回收站
    /// StockIcon 抓取失败）变成永远显示占位图；这里允许有限次退避重试。
    failed: HashMap<String, FailedIcon>,
    /// 每个文件已缓存过哪些图标的物理尺寸，用于尺寸切换期间找同路径的旧纹理临时占位。
    icon_sizes: HashMap<(String, String), Vec<u32>>,
    /// 当前期望的图标物理尺寸集合；`None` 表示尚未确定（此时不过滤任何响应）。
    icon_sizes_wanted: Option<Vec<u32>>,
    /// 缩略图最近使用时间戳（LRU 淘汰，键格式 `thumb:<size>:<mtime>:<path>`）。
    thumb_use: HashMap<String, u64>,
    thumb_clock: u64,
}

/// 单个键的提取失败状态。
#[derive(Clone, Copy)]
struct FailedIcon {
    attempts: u8,
    retry_at: std::time::Instant,
}

/// 失败后的最大尝试次数与退避间隔。
const ICON_FAIL_MAX_ATTEMPTS: u8 = 3;
const ICON_FAIL_BACKOFF: std::time::Duration = std::time::Duration::from_millis(1500);

/// 缩略图缓存上限（按条目数，超出后淘汰最久未使用的纹理）。
const THUMB_CACHE_LIMIT: usize = 512;

/// 纹理创建（`Context::load_texture`）的 CPU 侧累计：启动台加载诊断读取。
///
/// egui 会把同一帧内新增的纹理合并成一批交给渲染器上传，这里统计的是
/// 「CPU 组装 ColorImage + 登记纹理」的耗时，用于判断上传环节是否值得合并。
static UPLOAD_COUNT: AtomicU64 = AtomicU64::new(0);
static UPLOAD_SUM_US: AtomicU64 = AtomicU64::new(0);

/// `(次数, 总微秒)`。
pub fn upload_stats() -> (u64, u64) {
    (
        UPLOAD_COUNT.load(Ordering::Relaxed),
        UPLOAD_SUM_US.load(Ordering::Relaxed),
    )
}

/// 清零纹理上传统计（预取开始时调用）。
pub fn reset_upload_stats() {
    UPLOAD_COUNT.store(0, Ordering::Relaxed);
    UPLOAD_SUM_US.store(0, Ordering::Relaxed);
}

impl TextureCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn texture_id(&self, key: &str) -> Option<egui::TextureId> {
        self.textures.get(key).map(|t| t.id())
    }

    /// 该图标键是否已有可用纹理（就位）。
    pub fn has_icon(&self, key: &str) -> bool {
        self.textures.contains_key(key)
    }

    /// 该图标键是否已确认失败（不再等待，界面保持占位）。
    pub fn icon_failed(&self, key: &str) -> bool {
        self.failed.contains_key(key)
    }

    /// 该键是否允许发起（或重发）提取请求：未失败、或失败次数未达上限且已过退避时间。
    fn can_request(&self, key: &str) -> bool {
        match self.failed.get(key) {
            None => true,
            Some(f) => {
                f.attempts < ICON_FAIL_MAX_ATTEMPTS && std::time::Instant::now() >= f.retry_at
            }
        }
    }

    /// 记录一次提取失败；未达上限时安排退避后重试（并请求重绘触发重试）。
    fn mark_failed(&mut self, ctx: &egui::Context, key: &str) {
        let attempts = self
            .failed
            .get(key)
            .map_or(0, |f| f.attempts)
            .saturating_add(1);
        let retry_at = std::time::Instant::now() + ICON_FAIL_BACKOFF;
        if self.failed.len() >= 4096 && !self.failed.contains_key(key) {
            // 失败键数量到上限时淘汰任意一项，保证新键仍受重试次数约束。
            if let Some(victim) = self.failed.keys().next().cloned() {
                self.failed.remove(&victim);
            }
        }
        self.failed
            .insert(key.to_owned(), FailedIcon { attempts, retry_at });
        if attempts < ICON_FAIL_MAX_ATTEMPTS {
            ctx.request_repaint_after(ICON_FAIL_BACKOFF);
        }
    }

    /// 已缓存的图标纹理数量（不含缩略图），用于启动台打开时判断是否已预热。
    pub fn icon_count(&self) -> usize {
        self.textures
            .keys()
            .filter(|key| key.starts_with("icon:"))
            .count()
    }

    pub fn insert_response(&mut self, ctx: &egui::Context, resp: &IconResponse) {
        self.pending.remove(&resp.key);
        // 尺寸已切换：丢弃在途的旧尺寸响应，避免它们被 retain_icon_sizes 清理后又插回缓存。
        if let Some((_, _, size)) = parse_icon_key(&resp.key) {
            if self
                .icon_sizes_wanted
                .as_ref()
                .is_some_and(|wanted| !wanted.contains(&size))
            {
                log::debug!("丢弃过期尺寸图标纹理: {}", resp.key);
                return;
            }
        }
        if resp.rgba.is_empty() {
            self.mark_failed(ctx, &resp.key);
            return;
        }
        let Some(image) = rgba_to_color_image(resp.width, resp.height, &resp.rgba) else {
            self.mark_failed(ctx, &resp.key);
            return;
        };
        // 重试成功：清掉失败记录，避免后续再次进入退避/放弃分支。
        self.failed.remove(&resp.key);
        if self.textures.len() > 2048 {
            // 极端情况下限制缓存规模，避免长期运行后显存无限增长
            self.textures.clear();
            self.icon_sizes.clear();
            self.thumb_use.clear();
        }
        let upload_t0 = std::time::Instant::now();
        let handle = ctx.load_texture(&resp.key, image, egui::TextureOptions::LINEAR);
        UPLOAD_COUNT.fetch_add(1, Ordering::Relaxed);
        UPLOAD_SUM_US.fetch_add(upload_t0.elapsed().as_micros() as u64, Ordering::Relaxed);
        log::debug!(
            "图标纹理上传: {}（缓存共 {} 项）",
            resp.key,
            self.textures.len() + 1
        );
        if let Some((kind, path, size)) = parse_icon_key(&resp.key) {
            let sizes = self
                .icon_sizes
                .entry((kind.to_owned(), path.to_owned()))
                .or_default();
            if !sizes.contains(&size) {
                sizes.push(size);
            }
        }
        self.textures.insert(resp.key.clone(), handle);
        log::debug!(
            "ICON_TIMING upload t={} key={}",
            crate::platform::icons::timeline_us(),
            resp.key
        );
        if resp.key.starts_with("thumb:") {
            self.touch_thumb(&resp.key);
            self.evict_thumbs();
        }
    }

    /// 记录缩略图本次使用，供 LRU 淘汰判断（可见项每帧都会刷新）。
    fn touch_thumb(&mut self, key: &str) {
        self.thumb_clock += 1;
        let tick = self.thumb_clock;
        self.thumb_use.insert(key.to_owned(), tick);
    }

    /// 超出上限时淘汰最久未使用的缩略图纹理；正在显示的行每帧都会 touch，不会被误淘汰。
    fn evict_thumbs(&mut self) {
        while self.thumb_use.len() > THUMB_CACHE_LIMIT {
            let Some(victim) = self
                .thumb_use
                .iter()
                .min_by_key(|(_, tick)| *tick)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.thumb_use.remove(&victim);
            self.textures.remove(&victim);
        }
    }

    /// 确保 Shell 图标已请求；返回可用的纹理 id。
    ///
    /// 目标尺寸的纹理未就绪时，先返回同一路径其它尺寸的旧纹理让界面立即有图（
    /// 绘制端会临时拉伸），后台再解码新尺寸并替换，避免滑杆拖动时图标闪烁/消失。
    pub fn ensure_shell_icon(
        &mut self,
        tx: &IconSender,
        key: String,
        path: PathBuf,
        is_dir: bool,
        size: u32,
        system: Option<crate::model::SystemItem>,
    ) -> Option<egui::TextureId> {
        if let Some(id) = self.texture_id(&key) {
            return Some(id);
        }
        if !self.pending.contains(&key) && self.can_request(&key) {
            let task = IconTask::Shell {
                key: key.clone(),
                path,
                is_dir,
                size,
                system,
                cache: None,
            };
            if tx.send(IconJob::new(task)).is_ok() {
                self.pending.insert(key.clone());
            }
        }
        self.fallback_icon_id(&key)
    }

    /// 按给定顺序批量预取 Shell 图标：只入队，不阻塞 UI 线程。
    ///
    /// 扫描完成即调用，首屏可见项排在前面；已缓存/已排队/已失败的键跳过。
    pub fn prefetch_shell_icons(
        &mut self,
        tx: &IconSender,
        items: impl IntoIterator<Item = LauncherIconItem>,
        size: u32,
        dpi_permille: u32,
    ) {
        for item in items {
            let LauncherIconItem {
                key,
                path,
                is_dir,
                target,
                icon,
            } = item;
            if self.textures.contains_key(&key)
                || self.pending.contains(&key)
                || !self.can_request(&key)
            {
                continue;
            }
            let task = IconTask::Shell {
                key: key.clone(),
                path,
                is_dir,
                size,
                system: None,
                cache: Some(Box::new(crate::platform::icons::ShellCache {
                    target,
                    icon,
                    dpi_permille,
                })),
            };
            if tx.send(IconJob::new_launcher(task)).is_ok() {
                self.pending.insert(key);
            }
        }
    }

    /// 在同一路径已缓存的尺寸里找最接近目标的纹理作为占位。
    fn fallback_icon_id(&self, key: &str) -> Option<egui::TextureId> {
        let (kind, path, size) = parse_icon_key(key)?;
        let sizes = self.icon_sizes.get(&(kind.to_owned(), path.to_owned()))?;
        let best = sizes.iter().min_by_key(|s| s.abs_diff(size))?;
        self.textures
            .get(&format!("icon:{kind}:{best}:{path}"))
            .map(|t| t.id())
    }

    /// 图标尺寸变化后剔除不在期望集合中的缓存条目，避免滑杆每移动一步/切换显示器
    /// 都累积一整套纹理。键格式为 `icon:<d|f>:<size>:<path>`，路径中的冒号不参与分段。
    pub fn retain_icon_sizes(&mut self, sizes: &[u32]) {
        self.icon_sizes_wanted = Some(sizes.to_vec());
        let stale = |key: &String| parse_icon_key(key).is_some_and(|(_, _, v)| !sizes.contains(&v));
        self.textures.retain(|k, _| !stale(k));
        self.pending.retain(|k| !stale(k));
        self.failed.retain(|k, _| !stale(k));
        self.rebuild_icon_sizes();
    }

    /// 清除某个路径下所有图标键的失败记录（外部状态变化后允许重新提取）。
    pub fn clear_failures_for_path(&mut self, path: &std::path::Path) {
        let target = path.to_string_lossy();
        self.failed.retain(|key, _| {
            !parse_icon_key(key).is_some_and(|(_, cached, _)| cached == target.as_ref())
        });
    }

    /// 删除某个路径的全部图标/缩略图缓存（重命名或修改后旧纹理必须失效）。
    pub fn forget_path(&mut self, path: &std::path::Path) {
        let target = path.to_string_lossy();
        let stale = |key: &String| {
            parse_icon_key(key).is_some_and(|(_, cached, _)| cached == target.as_ref())
                || parse_thumb_key(key).is_some_and(|cached| cached == target.as_ref())
        };
        self.textures.retain(|k, _| !stale(k));
        self.pending.retain(|k| !stale(k));
        self.failed.retain(|k, _| !stale(k));
        self.thumb_use.retain(|k, _| !stale(k));
        self.icon_sizes
            .retain(|(_, cached), _| cached != target.as_ref());
    }

    fn rebuild_icon_sizes(&mut self) {
        self.icon_sizes.clear();
        for key in self.textures.keys() {
            if let Some((kind, path, size)) = parse_icon_key(key) {
                let sizes = self
                    .icon_sizes
                    .entry((kind.to_owned(), path.to_owned()))
                    .or_default();
                if !sizes.contains(&size) {
                    sizes.push(size);
                }
            }
        }
    }

    /// 确保图片缩略图已请求。
    pub fn ensure_thumbnail(
        &mut self,
        tx: &IconSender,
        key: String,
        path: PathBuf,
        max_size: u32,
    ) -> Option<egui::TextureId> {
        if let Some(id) = self.texture_id(&key) {
            return Some(id);
        }
        if self.pending.contains(&key) || !self.can_request(&key) {
            return None;
        }
        let task = IconTask::Thumbnail {
            key: key.clone(),
            path,
            max_size,
        };
        if tx.send(IconJob::new(task)).is_ok() {
            self.pending.insert(key);
        }
        None
    }

    /// 确保系统缩略图（IShellItemImageFactory，支持图片/PDF/Office 等）已请求。
    /// 命中缓存时同时返回纹理 id 与原始像素尺寸，便于按宽高比内接绘制。
    pub fn ensure_shell_thumb(
        &mut self,
        tx: &IconSender,
        key: String,
        path: PathBuf,
        size: u32,
    ) -> Option<(egui::TextureId, egui::Vec2)> {
        if let Some(tex) = self.textures.get(&key) {
            let id = tex.id();
            let natural = tex.size_vec2();
            self.touch_thumb(&key);
            return Some((id, natural));
        }
        if self.pending.contains(&key) || !self.can_request(&key) {
            return None;
        }
        let task = IconTask::ShellThumb {
            key: key.clone(),
            path,
            size,
        };
        if tx.send(IconJob::new(task)).is_ok() {
            self.pending.insert(key);
        }
        None
    }
}

/// 解析图标缓存键 `icon:<d|f>:<size>:<path>`（路径中的冒号不参与分段）。
fn parse_icon_key(key: &str) -> Option<(&str, &str, u32)> {
    let rest = key.strip_prefix("icon:")?;
    let (kind, rest) = rest.split_once(':')?;
    let (size, path) = rest.split_once(':')?;
    Some((kind, path, size.parse().ok()?))
}

/// 解析缩略图缓存键 `thumb:<size>:<mtime>:<path>`，返回路径部分。
fn parse_thumb_key(key: &str) -> Option<&str> {
    let rest = key.strip_prefix("thumb:")?;
    let (_, rest) = rest.split_once(':')?;
    let (_, path) = rest.split_once(':')?;
    Some(path)
}

/// 按槽位加载系统字体；返回可用的字体族名，整组缺失时为 `None`。
fn load_font_slot(
    fonts: &mut egui::FontDefinitions,
    name: &str,
    candidates: &[&str],
) -> Option<String> {
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                name.to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(bytes)),
            );
            return Some(name.to_owned());
        }
    }
    None
}

/// 安装界面字体：拉丁/中文/日文/韩文按当前语言决定优先级，其余作为缺字回退。
///
/// 切换语言时重新调用即可（`FontDefinitions` 每次重建）。
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let latin = load_font_slot(&mut fonts, "f_latin", &["C:\\Windows\\Fonts\\segoeui.ttf"]);
    let zh = load_font_slot(
        &mut fonts,
        "f_zh",
        &[
            "C:\\Windows\\Fonts\\Deng.ttf",
            "C:\\Windows\\Fonts\\simhei.ttf",
            "C:\\Windows\\Fonts\\msyh.ttf",
            "C:\\Windows\\Fonts\\simsun.ttc",
        ],
    );
    let ja = load_font_slot(
        &mut fonts,
        "f_ja",
        &[
            "C:\\Windows\\Fonts\\YuGothM.ttc",
            "C:\\Windows\\Fonts\\meiryo.ttc",
            "C:\\Windows\\Fonts\\msgothic.ttc",
        ],
    );
    let ko = load_font_slot(
        &mut fonts,
        "f_ko",
        &[
            "C:\\Windows\\Fonts\\malgun.ttf",
            "C:\\Windows\\Fonts\\malgunbd.ttf",
        ],
    );

    // 当前语言优先，其它槽位随后补缺字；字形在三套 CJK 字体间共享。
    let order = match crate::i18n::lang() {
        crate::i18n::Lang::Zh => [&zh, &ja, &ko, &latin],
        crate::i18n::Lang::Ja => [&ja, &zh, &ko, &latin],
        crate::i18n::Lang::Ko => [&ko, &zh, &ja, &latin],
        _ => [&latin, &zh, &ja, &ko],
    };
    let mut chain: Vec<String> = Vec::new();
    for name in order.into_iter().flatten() {
        chain.push(name.clone());
    }
    if chain.is_empty() {
        log::warn!("未找到可用的界面字体，界面文字可能显示异常");
    }
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .splice(0..0, chain.iter().cloned());
    }
    // 桌面名称专用粗体族：只供桌面标签使用，不改变其它界面的字重。
    // 粗体文件缺失/读取失败时整族回退到 Proportional 的现有字体（描边不受影响）。
    let defaults = fonts
        .families
        .get(&egui::FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut bold_family = Vec::with_capacity(defaults.len() + 1);
    for path in [
        "C:\\Windows\\Fonts\\Dengb.ttf",
        "C:\\Windows\\Fonts\\msyhbd.ttc",
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "zh_bold".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(bytes)),
            );
            bold_family.push("zh_bold".to_owned());
            break;
        }
    }
    bold_family.extend(defaults);
    fonts
        .families
        .insert(egui::FontFamily::Name("zh_bold".into()), bold_family);
    ctx.set_fonts(fonts);
}

/// 把裁剪后的文本画进给定宽度（先按字符估算截断，避免文本溢出格子）。
pub fn fit_text(name: &str, cell_w: f32, font_size: f32) -> String {
    let approx_char_w = (font_size * 0.62).max(1.0);
    let max_chars = ((cell_w / approx_char_w).floor() as usize).max(4);
    crate::util::truncate_chars(name, max_chars)
}

/// 统一的圆角矩形填充 + 假阴影（多层半透明描边模拟，成本极低）。
pub fn rounded_card(
    painter: &egui::Painter,
    rect: egui::Rect,
    radius: u8,
    fill: egui::Color32,
    shadow: bool,
) {
    if shadow {
        for i in 0..3u8 {
            let expand = 2.0 + i as f32 * 3.0;
            painter.rect_filled(
                rect.expand(expand),
                egui::CornerRadius::same(radius.saturating_add(i + 2)),
                egui::Color32::from_black_alpha(14 - i * 4),
            );
        }
    }
    painter.rect_filled(rect, egui::CornerRadius::same(radius), fill);
}

/// 取色盘（盒子配色用）。
///
/// 每两档之间在色相或明度上都拉得开：同色系只留最能区分的两档（橄榄/琥珀靠明度区分、
/// 梅紫/罗兰紫靠色相区分），其余按色相铺满一圈，深灰与钢蓝这类肉眼难分的档位已合并。
pub const BOX_PRESETS: [[u8; 3]; 10] = [
    [58, 78, 120],  // 藏青
    [46, 96, 84],   // 墨绿
    [112, 66, 88],  // 梅紫
    [96, 84, 46],   // 橄榄
    [52, 52, 60],   // 石墨
    [92, 56, 110],  // 罗兰紫
    [170, 66, 58],  // 砖红
    [190, 130, 52], // 琥珀
    [58, 130, 68],  // 草绿
    [56, 128, 156], // 湖蓝
];

#[cfg(test)]
mod tests {
    use super::{parse_icon_key, TextureCache};
    use crate::platform::icons::IconResponse;

    fn response(key: &str) -> IconResponse {
        IconResponse {
            key: key.to_owned(),
            width: 2,
            height: 2,
            rgba: vec![255; 2 * 2 * 4],
            done_us: 0,
        }
    }

    #[test]
    fn parse_icon_key_keeps_windows_path_intact() {
        let (kind, path, size) = parse_icon_key(r"icon:d:48:C:\Users\Neil\Desktop\项目").unwrap();
        assert_eq!(kind, "d");
        assert_eq!(size, 48);
        assert_eq!(path, r"C:\Users\Neil\Desktop\项目");
        assert_eq!(parse_icon_key(r"thumb:64:C:\a.png"), None);
    }

    #[test]
    fn stale_size_response_is_dropped_after_prune() {
        let ctx = egui::Context::default();
        let mut cache = TextureCache::new();
        let stale = r"icon:d:48:C:\Users\Neil\Desktop\a.lnk".to_owned();
        let fresh = r"icon:d:72:C:\Users\Neil\Desktop\a.lnk".to_owned();

        // 尚未确定期望尺寸时，任何响应都应被接受（启动首屏不能丢图）。
        cache.insert_response(&ctx, &response(&stale));
        assert!(cache.texture_id(&stale).is_some());

        // 尺寸切到 72 后清理旧尺寸，并在途的 48px 响应即使晚到也不能再插回。
        cache.retain_icon_sizes(&[72]);
        assert!(cache.texture_id(&stale).is_none());
        cache.insert_response(&ctx, &response(&stale));
        assert!(cache.texture_id(&stale).is_none());

        cache.insert_response(&ctx, &response(&fresh));
        assert!(cache.texture_id(&fresh).is_some());
    }

    /// 一次失败不能永久占位：按退避重试，达到上限才放弃；重试成功要清掉失败记录。
    #[test]
    fn failed_icon_retries_with_backoff_then_gives_up() {
        let ctx = egui::Context::default();
        let mut cache = TextureCache::new();
        let key = r"icon:rb0:72::::{645FF040-5081-101B-9F08-00AA002F954E}";
        assert!(cache.can_request(key));

        for attempt in 1..=super::ICON_FAIL_MAX_ATTEMPTS {
            cache.mark_failed(&ctx, key);
            assert!(cache.icon_failed(key));
            assert!(!cache.can_request(key), "退避期内不应重发");
            // 把退避截止时间拨到过去，模拟时间流逝。
            cache.failed.get_mut(key).unwrap().retry_at =
                std::time::Instant::now() - std::time::Duration::from_millis(1);
            assert_eq!(
                cache.can_request(key),
                attempt < super::ICON_FAIL_MAX_ATTEMPTS,
                "第 {attempt} 次失败后的重试资格"
            );
        }

        // 重试成功后失败记录应被清除，避免再次进入退避。
        cache.insert_response(&ctx, &response(key));
        assert!(cache.texture_id(key).is_some());
        assert!(!cache.icon_failed(key));
        assert!(cache.can_request(key));
    }

    /// 视口构造必须把透明属性写成 `Some(..)`：`None` 在 eframe 0.37 里会继承
    /// 根视口的 `true`，让“不透明窗口”变成 DWM 玻璃窗口。
    #[test]
    fn viewport_builder_sets_transparency_explicitly() {
        assert_eq!(super::viewport_builder(true).transparent, Some(true));
        assert_eq!(super::viewport_builder(false).transparent, Some(false));
    }

    /// 防回归：除根视口（`main.rs`）与这个构造器本身外，源码中不允许再出现
    /// `ViewportBuilder::default()` / `with_transparent`。新增独立窗口必须走
    /// `viewport_builder(bool)`，否则就会重演“设置窗口闪出桌面图标”的问题。
    #[test]
    fn child_viewports_go_through_viewport_builder() {
        fn collect(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }

        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect(&src, &mut files);
        assert!(!files.is_empty(), "未找到源码目录: {}", src.display());

        for path in files {
            let rel = path.strip_prefix(&src).unwrap_or(&path);
            // 根视口在 main.rs 显式设置 transparent；构造器自身在 ui/mod.rs。
            if rel == std::path::Path::new("main.rs") || rel == std::path::Path::new("ui/mod.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(
                !text.contains("ViewportBuilder::default()"),
                "{} 直接使用了 ViewportBuilder::default()，请改用 ui::viewport_builder(bool)",
                rel.display()
            );
            assert!(
                !text.contains("with_transparent"),
                "{} 直接设置了 with_transparent，请改用 ui::viewport_builder(bool)",
                rel.display()
            );
        }
    }
}
