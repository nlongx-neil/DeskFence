//! 全屏启动台视图。
//!
//! 重建说明：原实现随 `app.rs` 迁移时丢失，本文件按现有数据结构与事件契约还原：
//! - 布局容量：`ui::launcher::paginate`（与绘制使用同一套行/标题高度）；
//! - 排序与命中：`refresh_launcher_cache`（`ordered_search` 的缓存）；
//! - 打开前状态：`open_launcher` 负责工作区矩形、清空查询/页码、聚焦、壁纸预模糊；
//! - 关闭：`close_launcher` 负责还焦点给原窗口。

use super::*;

/// 磁贴宽（逻辑点）。
///
/// 取自原实现日志：`tile=118x106`（3840×2088、缩放 1.5 的工作区）。
const TILE_W: f32 = 120.0;
/// 磁贴高：48pt 图标 + 间距 + 两行名称。
const TILE_H: f32 = 112.0;
/// 磁贴间距（原日志 9 列 × 128 步进 - 118 = 10）。
const TILE_GAP: f32 = 12.0;
/// 分组标题行高（13pt 单行）。
const TITLE_H: f32 = 22.0;
/// 内容区顶部内边距。
const TOP_PAD: f32 = 0.0;
/// 图标逻辑尺寸（1:1，不拉伸）。
const ICON_PT: f32 = 48.0;
/// 列数上限。
const MAX_COLS: usize = 12;
/// 内容网格最大宽度（原日志 `content_w=1180`，2560 逻辑宽下为 9 列）。
const MAX_CONTENT_W: f32 = 1180.0;
/// 搜索框上边距与高度（原截图：约 50pt 起、50pt 高）。
const SEARCH_TOP: f32 = 50.0;
const SEARCH_H: f32 = 48.0;
/// 网格内容区顶部与底部保留：单页 46；多页再加页码点一行 28。
///
/// 原日志 `grid_h=1206`（单页）/`1178`（多页）对应 1392 - 140 - 46 / - 74。
const GRID_TOP: f32 = 164.0;
const FOOTER_RESERVE: f32 = 46.0;
const DOTS_RESERVE: f32 = 28.0;
/// 滚轮翻页阈值。
const WHEEL_STEP: f32 = 45.0;

/// 启动台图标的纹理缓存键（与桌面图标共用 `icon:<d|f>:<size>:<path>` 格式）。
fn icon_key(entry: &ui::launcher::Entry, size: u32) -> String {
    format!(
        "icon:{}:{}:{}",
        if entry.is_dir { "d" } else { "f" },
        size,
        entry.path.display()
    )
}

/// 方向键步进方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepDir {
    Left,
    Right,
    Up,
    Down,
}

/// 把一页的条目按绘制顺序排成「行 × 列」的格子。
///
/// 与 `ui::launcher::paginate` 的换行规则一致：组切换时若当前行没满，先收尾
/// （空位保持 `None`），再从新行左端继续。返回的每个格子是该条目在过滤结果中的位置。
fn page_rows(
    groups: &[ui::launcher::Group],
    range: &std::ops::Range<usize>,
    cols: usize,
) -> Vec<Vec<Option<usize>>> {
    let cols = cols.max(1);
    let mut rows: Vec<Vec<Option<usize>>> = Vec::new();
    let mut col = cols;
    let mut prev: Option<ui::launcher::Group> = None;
    for i in range.clone() {
        let group = groups[i];
        if prev != Some(group) {
            // 上一组停在半行 → 补齐空位后再换行；整行结束（col == cols）则无需补。
            if col != cols && col != 0 {
                if let Some(row) = rows.last_mut() {
                    row.resize(cols, None);
                }
                col = cols;
            }
            prev = Some(group);
        }
        if col == cols {
            rows.push(vec![None; cols]);
            col = 0;
        }
        rows.last_mut().expect("刚压入的行")[col] = Some(i);
        col += 1;
    }
    if let Some(row) = rows.last_mut() {
        row.resize(cols, None);
    }
    rows
}

/// 找出某个条目在页内的（行，列）。
fn find_cell(rows: &[Vec<Option<usize>>], index: usize) -> Option<(usize, usize)> {
    rows.iter().enumerate().find_map(|(r, row)| {
        row.iter()
            .position(|cell| *cell == Some(index))
            .map(|c| (r, c))
    })
}

/// 方向键选中移动（纯函数）：返回新的 `(页, 过滤结果位置)`。
///
/// 规则：
/// - 左右在行内移动；右边界跨到下一页同一行最左项，左边界跨到上一页同一行最右项；
///   目标页该行不存在（尾页不满）时落到该页最后一个条目；
/// - 上下按同列移动；越界时跨到相邻页同列，目标页该列不存在时落到该页最后一个条目；
/// - 组标题造成的空单元格一律跳过，不会把选中停在空位；
/// - 全局首/尾夹住，不环绕。
pub(crate) fn step_selection(
    groups: &[ui::launcher::Group],
    pages: &[std::ops::Range<usize>],
    page: usize,
    index: usize,
    dir: StepDir,
    cols: usize,
) -> (usize, usize) {
    let cols = cols.max(1);
    if pages.is_empty() || page >= pages.len() || groups.is_empty() {
        return (page, index);
    }
    let rows = page_rows(groups, &pages[page], cols);
    let Some((r, c)) = find_cell(&rows, index) else {
        return (page, index);
    };

    match dir {
        StepDir::Right => {
            if c + 1 < cols {
                // 同行右侧；遇到组标题空位就继续找下一个实际条目。
                if let Some(next) = rows[r][c + 1] {
                    return (page, next);
                }
                if let Some(next) = rows[r + 1..]
                    .iter()
                    .find_map(|row| row.iter().flatten().next().copied())
                {
                    return (page, next);
                }
            }
            // 行末/右边界：到下一页同一行最左项；该行不存在则落该页最后一项。
            if page + 1 < pages.len() {
                let target = &pages[page + 1];
                if target.start < target.end {
                    let next_rows = page_rows(groups, target, cols);
                    if let Some(next) = next_rows
                        .get(r)
                        .and_then(|row| row.iter().flatten().next().copied())
                    {
                        return (page + 1, next);
                    }
                    return (page + 1, target.end - 1);
                }
            }
            // 没有下一页：页内继续走一项，全局末项夹住。
            if index + 1 < pages[page].end {
                (page, index + 1)
            } else {
                (page, index)
            }
        }
        StepDir::Left => {
            if c > 0 {
                if let Some(prev) = rows[r][c - 1] {
                    return (page, prev);
                }
                if let Some(prev) = rows[..r]
                    .iter()
                    .rev()
                    .find_map(|row| row.iter().rev().flatten().next().copied())
                {
                    return (page, prev);
                }
            }
            // 行首/左边界：到上一页同一行最右项；该行不存在则落该页最后一项。
            if page > 0 {
                let target = &pages[page - 1];
                if target.start < target.end {
                    let prev_rows = page_rows(groups, target, cols);
                    if let Some(prev) = prev_rows
                        .get(r)
                        .and_then(|row| row.iter().rev().flatten().next().copied())
                    {
                        return (page - 1, prev);
                    }
                    return (page - 1, target.end - 1);
                }
            }
            // 没有上一页：页内回退一项，全局首项夹住。
            if index > pages[page].start {
                (page, index - 1)
            } else {
                (page, index)
            }
        }
        StepDir::Up => {
            // 页内同列向上，跳过组标题空位。
            if let Some(prev) = rows[..r]
                .iter()
                .rev()
                .find_map(|row| row.get(c).copied().flatten())
            {
                return (page, prev);
            }
            if page > 0 {
                let target = &pages[page - 1];
                if target.start < target.end {
                    let prev_rows = page_rows(groups, target, cols);
                    if let Some(prev) = prev_rows
                        .iter()
                        .rev()
                        .find_map(|row| row.get(c).copied().flatten())
                    {
                        return (page - 1, prev);
                    }
                    return (page - 1, target.end - 1);
                }
            }
            (page, index)
        }
        StepDir::Down => {
            // 页内同列向下，跳过组标题空位。
            if let Some(next) = rows[r + 1..]
                .iter()
                .find_map(|row| row.get(c).copied().flatten())
            {
                return (page, next);
            }
            if page + 1 < pages.len() {
                let target = &pages[page + 1];
                if target.start < target.end {
                    let next_rows = page_rows(groups, target, cols);
                    if let Some(next) = next_rows
                        .iter()
                        .find_map(|row| row.get(c).copied().flatten())
                    {
                        return (page + 1, next);
                    }
                    return (page + 1, target.end - 1);
                }
            }
            (page, index)
        }
    }
}

/// 显式切页（PageUp/PageDown、滚轮、点击页码点）后的选中项：
/// 尽量保持原来的（行，列）；目标页该格不存在时落到该页最后一个条目。
pub(crate) fn select_on_page(
    groups: &[ui::launcher::Group],
    pages: &[std::ops::Range<usize>],
    from_page: usize,
    to_page: usize,
    index: usize,
    cols: usize,
) -> usize {
    let cols = cols.max(1);
    if pages.is_empty() || from_page >= pages.len() || to_page >= pages.len() {
        return index;
    }
    let target = &pages[to_page];
    if target.start >= target.end {
        return index;
    }
    let from_rows = page_rows(groups, &pages[from_page], cols);
    if let Some((r, c)) = find_cell(&from_rows, index) {
        if let Some(found) = page_rows(groups, target, cols)
            .get(r)
            .and_then(|row| row.get(c).copied().flatten())
        {
            return found;
        }
    }
    target.end - 1
}

impl DeskApp {
    /// 绘制启动台；关闭/启动等副作用在视口闭包结束后统一执行。
    pub(super) fn show_launcher(&mut self) {
        if !self.launcher_open {
            return;
        }
        // 排序/搜索缓存：query、条目版本、使用记录版本未变时零重算。
        self.refresh_launcher_cache();
        // 把缓存内容取出复用（避免每帧克隆条目），帧末原样放回。
        let Some(mut cache) = self.launcher_cache.take() else {
            return;
        };
        let entries = std::mem::take(&mut cache.ordered);
        let hits = std::mem::take(&mut cache.filtered);
        let query_hits = std::mem::take(&mut cache.query_hits);

        let scale = self.scale.max(1.0);
        let rect = self.launcher_rect;
        let position = egui::pos2(rect.x as f32 / scale, rect.y as f32 / scale);
        let size = egui::vec2(rect.w as f32 / scale, rect.h as f32 / scale);
        let viewport_id = egui::ViewportId::from_hash_of("deskneat-launcher");
        let builder = crate::ui::viewport_builder(true)
            .with_title(crate::i18n::tr("DeskNeat · 启动台"))
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_position(position)
            .with_inner_size(size)
            .with_taskbar(false);

        let pal = self.pal;
        let bg = self.launcher_bg.clone();
        let mut query_text = self.launcher_query.clone();
        let start_page = self.launcher_page;
        let mut page = start_page;
        let mut page_anim = self.launcher_page_changed_at;
        let mut sel = self.launcher_sel;
        let mut wheel = self.launcher_wheel_accum;
        let mut close = false;
        let mut launch: Option<usize> = None;
        // 软件类型筛选：点击后下一帧按新筛选重建缓存（本帧点击立即高亮）。
        let mut soft = self.launcher_soft;
        // 右键「从启动台隐藏」：先记录，视口闭包外统一写配置。
        let mut hide_request: Option<std::path::PathBuf> = None;
        // 右键「软件分类」：None 表示清除手动标签，Some 表示指定分类。
        let mut tag_request: Option<(std::path::PathBuf, Option<SoftwareFilter>)> = None;
        let mut want_focus = self.launcher_focus_text;
        let anim_start = self
            .launcher_anim_start
            .unwrap_or_else(std::time::Instant::now);
        let icon_px = (ICON_PT * scale).round().max(16.0) as u32;
        let icon_tx = self.icon_tx.clone();
        let textures = &mut self.textures;
        let label_cache = &mut self.label_cache;
        // 逐帧明细（LAUNCHER_FRAME / LAUNCHER_VISIBLE / LAUNCHER_ICON）只在诊断开关下输出。
        let verbose = std::env::var("DESKNEAT_LAUNCHER_PERF").is_ok();
        let mut frame_logged = self.launcher_perf_frame_logged;
        let mut painted = std::mem::take(&mut self.launcher_perf_painted);
        let mut perf = self.launcher_perf.take();

        self.ctx
            .show_viewport_immediate(viewport_id, builder, |ui, _class| {
                let full = ui.max_rect();
                let painter = ui.painter().clone();

                // 背景：预模糊壁纸 + 上浅下深渐变蒙版；无壁纸时回退纯色渐变。
                // 先铺一层不透明底色，避免窗口透明导致桌面叠加层的元素透出来。
                painter.rect_filled(full, CornerRadius::ZERO, Color32::from_rgb(0x14, 0x16, 0x1A));
                if let Some(tex) = &bg {
                    painter.image(
                        tex.id(),
                        full,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    ui::theme::paint_vertical_gradient(
                        &painter,
                        full,
                        Color32::from_black_alpha(120),
                        Color32::from_black_alpha(200),
                    );
                } else {
                    ui::theme::paint_vertical_gradient(
                        &painter,
                        full,
                        Color32::from_rgb(0x24, 0x27, 0x2C),
                        Color32::from_rgb(0x11, 0x12, 0x15),
                    );
                }

                // 网格：列数由内容宽度算出（上限 12），整块居中；搜索框与网格同宽。
                let content_w = (full.width() - 96.0).clamp(280.0, MAX_CONTENT_W);
                let cols = (((content_w + TILE_GAP) / (TILE_W + TILE_GAP)).floor() as usize)
                    .clamp(1, MAX_COLS);
                let grid_w = cols as f32 * (TILE_W + TILE_GAP) - TILE_GAP;
                let grid_left = full.left() + (full.width() - grid_w) * 0.5;

                // 搜索框：聚焦时描边用强调色，光标/选区颜色随主题。
                let search_rect = Rect::from_min_size(
                    egui::pos2(grid_left, full.top() + SEARCH_TOP),
                    egui::vec2(grid_w, SEARCH_H),
                );
                let search_id = Id::unique("launcher-search");
                let focused = ui.memory(|m| m.has_focus(search_id));
                painter.rect_filled(
                    search_rect,
                    CornerRadius::same(ui::theme::RADIUS_MD),
                    Color32::from_black_alpha(115),
                );
                painter.rect_stroke(
                    search_rect,
                    CornerRadius::same(ui::theme::RADIUS_MD),
                    Stroke::new(
                        if focused { 2.0 } else { 1.0 },
                        if focused {
                            pal.accent
                        } else {
                            Color32::from_white_alpha(31)
                        },
                    ),
                    egui::StrokeKind::Inside,
                );

                let clear_w = if query_text.is_empty() { 0.0 } else { 44.0 };
                let text_rect = Rect::from_min_max(
                    egui::pos2(search_rect.left() + 18.0, search_rect.center().y - 14.0),
                    egui::pos2(
                        search_rect.right() - 12.0 - clear_w,
                        search_rect.center().y + 14.0,
                    ),
                );
                ui.visuals_mut().selection.bg_fill = pal.selection;
                ui.visuals_mut().selection.stroke = Stroke::new(1.0, pal.accent);
                ui.visuals_mut().text_cursor.stroke = Stroke::new(1.5, pal.accent);
                let search_resp = ui.put(
                    text_rect,
                    egui::TextEdit::singleline(&mut query_text)
                        .id(search_id)
                        .frame(egui::Frame::NONE)
                        .font(egui::FontId::proportional(18.0))
                        .text_color(Color32::WHITE)
                        .hint_text(
                            egui::RichText::new(crate::i18n::tr("搜索应用…"))
                                .color(Color32::from_white_alpha(140)),
                        )
                        .desired_width(f32::INFINITY)
                        .margin(egui::Margin::symmetric(0, 0)),
                );
                if want_focus {
                    search_resp.request_focus();
                    want_focus = false;
                }
                let mut hit_ui = search_resp.hovered()
                    || search_rect.contains(
                        ui.input(|i| i.pointer.latest_pos())
                            .unwrap_or(egui::Pos2::ZERO),
                    );
                if !query_text.is_empty() {
                    let clear_rect = Rect::from_center_size(
                        egui::pos2(search_rect.right() - 24.0, search_rect.center().y),
                        egui::vec2(28.0, 28.0),
                    );
                    if glyph_button(
                        ui,
                        clear_rect,
                        ("launcher-clear", 0),
                        crate::ui::icons::Icon::Close,
                        Color32::from_white_alpha(170),
                        &pal,
                    ) {
                        query_text.clear();
                    }
                }

                // 软件类型筛选：全部 + 有内容的类别（当前选中项即使为 0 也保留）。
                let chip_h = 22.0;
                let chip_y = search_rect.bottom() + 10.0;
                let mut chip_x = grid_left;
                let mut soft_counts = [0usize; 8];
                for &i in &query_hits {
                    if let Some(entry) = entries.get(i) {
                        soft_counts[entry.category.index()] += 1;
                    }
                }
                for filter in SoftwareFilter::TABS {
                    // 「其他」没有内容时不显示；六个固定类别始终可见（方便快速筛选）。
                    if filter == SoftwareFilter::Other
                        && soft_counts[filter.index()] == 0
                        && soft != filter
                    {
                        continue;
                    }
                    let label = if filter == SoftwareFilter::All || soft_counts[filter.index()] == 0
                    {
                        filter.label().to_string()
                    } else {
                        format!("{} {}", filter.label(), soft_counts[filter.index()])
                    };
                    let text_w = painter
                        .layout_no_wrap(
                            label.clone(),
                            egui::FontId::proportional(11.5),
                            Color32::WHITE,
                        )
                        .size()
                        .x;
                    let w = text_w + 20.0;
                    let rect =
                        Rect::from_min_size(egui::pos2(chip_x, chip_y), egui::vec2(w, chip_h));
                    let resp = ui.interact(
                        rect,
                        Id::unique(("launcher-soft", filter.index())),
                        Sense::click(),
                    );
                    // 分类标签也是有效点击区域：计入 hit_ui，避免被「点击空白关闭」误判。
                    hit_ui |= resp.hovered();
                    let selected = soft == filter;
                    painter.rect_filled(
                        rect,
                        CornerRadius::same(11),
                        if selected {
                            pal.accent
                        } else {
                            Color32::from_black_alpha(105)
                        },
                    );
                    if resp.hovered() && !selected {
                        painter.rect_stroke(
                            rect,
                            CornerRadius::same(11),
                            Stroke::new(1.0, Color32::from_white_alpha(60)),
                            egui::StrokeKind::Inside,
                        );
                    }
                    painter.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        label,
                        egui::FontId::proportional(11.5),
                        if selected {
                            Color32::WHITE
                        } else {
                            Color32::from_white_alpha(200)
                        },
                    );
                    if resp.clicked() && !selected {
                        soft = filter;
                        page = 0;
                        sel = 0;
                        page_anim = Some(std::time::Instant::now());
                    }
                    chip_x += w + 8.0;
                }

                // 结果与分页：查询为空时按分组分页；有查询时结果单页。
                let query_empty = crate::ui::launcher::normalize_query(&query_text).is_empty();
                let hit_groups: Vec<ui::launcher::Group> =
                    hits.iter().map(|&i| entries[i].group).collect();
                // 结果统计与快捷键提示。
                painter.text(
                    egui::pos2(grid_left, chip_y + chip_h + 4.0),
                    Align2::LEFT_TOP,
                    crate::i18n::trf(
                        "{} 项   ↑↓←→ 选择   PageUp/PageDown·滚轮翻页   Enter 打开   Esc 退出",
                        &[&hits.len()],
                    ),
                    egui::FontId::proportional(11.5),
                    Color32::from_white_alpha(153),
                );
                let (mut pages, single_page) = if query_empty {
                    // 多页时底部给页码点再留一行；先按单页算，页数 >1 再收紧。
                    let single_h =
                        (full.bottom() - GRID_TOP - FOOTER_RESERVE).max(TILE_H + TITLE_H);
                    let mut pages = crate::ui::launcher::paginate(
                        hit_groups.iter().copied(),
                        cols,
                        single_h,
                        TILE_H,
                        TILE_GAP,
                        TITLE_H,
                        TOP_PAD,
                    );
                    if pages.len() > 1 {
                        let multi_h = (full.bottom() - GRID_TOP - FOOTER_RESERVE - DOTS_RESERVE)
                            .max(TILE_H + TITLE_H);
                        pages = crate::ui::launcher::paginate(
                            hit_groups.iter().copied(),
                            cols,
                            multi_h,
                            TILE_H,
                            TILE_GAP,
                            TITLE_H,
                            TOP_PAD,
                        );
                    }
                    (pages, false)
                } else {
                    // 搜索结果固定单页（页码隐藏）。
                    let single: Vec<std::ops::Range<usize>> =
                        std::iter::once(0..hits.len()).collect();
                    (single, true)
                };
                // 无命中时 `paginate` 会返回空页列表；补一页空区间，后续索引保持有效。
                if pages.is_empty() {
                    pages.push(0..hits.len());
                }
                let page_count = pages.len().max(1);
                page = page.min(page_count - 1);
                if hits.is_empty() {
                    sel = 0;
                } else if !pages[page].contains(&sel) {
                    sel = pages[page].start;
                }

                // 加载计时的就位目标：首屏 = 第 1 页实际绘制的条目；全部 = 所有条目。
                // 冷启动打开时条目尚未扫完，这里会在扫描完成后的下一帧自动补建。
                if let Some(p) = perf.as_mut() {
                    if !hits.is_empty() {
                        if p.all_keys.is_empty() {
                            p.all_keys = entries.iter().map(|e| icon_key(e, icon_px)).collect();
                        }
                        if p.page1_keys.is_empty() {
                            p.page1_keys = pages[0]
                                .clone()
                                .map(|i| icon_key(&entries[hits[i]], icon_px))
                                .collect();
                        }
                    }
                }

                // 键盘：↑↓←→ 逐项移动（搜索框聚焦时 ←→ 归光标编辑）；
                // PageUp/PageDown 翻页；滚轮翻页；Enter 启动；Esc 关闭。
                let (left, right, pgup, pgdn, up, down, enter, esc) = ui.input(|i| {
                    (
                        i.key_pressed(egui::Key::ArrowLeft),
                        i.key_pressed(egui::Key::ArrowRight),
                        i.key_pressed(egui::Key::PageUp),
                        i.key_pressed(egui::Key::PageDown),
                        i.key_pressed(egui::Key::ArrowUp),
                        i.key_pressed(egui::Key::ArrowDown),
                        i.key_pressed(egui::Key::Enter),
                        i.key_pressed(egui::Key::Escape),
                    )
                });
                let mut flip = 0isize;
                if !single_page && query_empty {
                    if pgup {
                        flip = -1;
                    }
                    if pgdn {
                        flip = 1;
                    }
                }
                // 滚轮：累计 45pt 翻一页。
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if !single_page {
                    wheel += scroll;
                    while wheel.abs() >= WHEEL_STEP {
                        flip += if wheel > 0.0 { -1 } else { 1 };
                        wheel -= if wheel > 0.0 { WHEEL_STEP } else { -WHEEL_STEP };
                    }
                } else {
                    wheel = 0.0;
                }
                // 逐项移动：与翻页共用同一套「页内定位 + 跨页搬运」。
                // 搜索框聚焦且已有查询时，←→ 留给光标编辑；空查询时按方向键视为
                // 明确要移动选中，先交出文本焦点再搬动。
                if !hits.is_empty() {
                    let mut text_focused = ui.memory(|m| m.has_focus(search_id));
                    let mut step = None;
                    if (left || right) && (!text_focused || query_text.is_empty()) {
                        if text_focused {
                            ui.ctx().memory_mut(|m| m.surrender_focus(search_id));
                            text_focused = false;
                        }
                        step = Some(if left { StepDir::Left } else { StepDir::Right });
                    }
                    if up || down {
                        if text_focused {
                            ui.ctx().memory_mut(|m| m.surrender_focus(search_id));
                        }
                        step = Some(if up { StepDir::Up } else { StepDir::Down });
                    }
                    if let Some(dir) = step {
                        let (next_page, next_sel) =
                            step_selection(&hit_groups, &pages, page, sel, dir, cols);
                        page = next_page;
                        sel = next_sel;
                    }
                }
                if flip != 0 {
                    let next = (page as isize + flip).clamp(0, page_count as isize - 1) as usize;
                    if next != page {
                        sel = select_on_page(&hit_groups, &pages, page, next, sel, cols);
                        page = next;
                    }
                }
                // Enter 只在有命中时启动；`sel` 是过滤结果中的位置。
                if enter && !hits.is_empty() {
                    launch = Some(sel);
                }
                if esc {
                    close = true;
                }

                // 整页淡入 + 切页淡入（页码变化即重新计时，回访旧页也会淡入）。
                // 不再逐项错峰：77 项按 12ms 递延会让总时长超过 1s，看起来就是
                // 「图标几个几个冒出来」——用户已经明确不接受这种节奏。
                let elapsed = anim_start.elapsed().as_secs_f32();
                if page != start_page {
                    page_anim = Some(std::time::Instant::now());
                }
                let page_fade =
                    page_anim.map_or(1.0, |t| (t.elapsed().as_secs_f32() / 0.14).clamp(0.0, 1.0));
                if elapsed < 0.14 || page_fade < 1.0 {
                    ui.ctx().request_repaint();
                }

                if hits.is_empty() {
                    painter.text(
                        egui::pos2(full.center().x, full.center().y - 10.0),
                        Align2::CENTER_CENTER,
                        crate::i18n::tr("未找到匹配的应用"),
                        egui::FontId::proportional(18.0),
                        Color32::from_white_alpha(219),
                    );
                    painter.text(
                        egui::pos2(full.center().x, full.center().y + 22.0),
                        Align2::CENTER_CENTER,
                        crate::i18n::tr("试试全拼、首字母或英文名"),
                        egui::FontId::proportional(12.5),
                        Color32::from_white_alpha(150),
                    );
                    painter.text(
                        egui::pos2(full.center().x, full.center().y + 46.0),
                        Align2::CENTER_CENTER,
                        crate::i18n::tr("按 Esc 退出"),
                        egui::FontId::proportional(11.5),
                        Color32::from_white_alpha(153),
                    );
                }

                // 绘制当前页：几何与 `paginate` 完全一致（标题 → 磁贴行）。
                // 本帧「不透明度已达 1」的条目数：纹理就位不代表用户已经看得见。
                let mut opaque = 0usize;
                let range = pages[page].clone();
                let mut y = GRID_TOP + TOP_PAD;
                let mut x = 0usize;
                let mut prev: Option<crate::ui::launcher::Group> = None;
                let mut any_hover = false;
                // 当前页还有图标在途：本帧结束后按 16ms 节拍继续重绘，
                // 避免只在 IconLoaded 事件到达时重绘导致 38–145ms 的空等。
                let mut waiting_icon = false;
                // `paginate` 的区间是过滤结果（hits）上的位置，绘制/选中同样用该位置。
                for i in range.clone() {
                    let entry = &entries[hits[i]];
                    if prev != Some(entry.group) {
                        if prev.is_some() && x != 0 {
                            y += TILE_H + TILE_GAP;
                            x = 0;
                        }
                        painter.text(
                            egui::pos2(grid_left, y + 1.0),
                            Align2::LEFT_TOP,
                            entry.group.title(),
                            egui::FontId::proportional(13.0),
                            Color32::from_white_alpha(184),
                        );
                        y += TITLE_H;
                        prev = Some(entry.group);
                    }
                    let cell = Rect::from_min_size(
                        egui::pos2(grid_left + x as f32 * (TILE_W + TILE_GAP), y),
                        egui::vec2(TILE_W, TILE_H),
                    );
                    let resp = ui.interact(cell, Id::unique(("launcher-item", i)), Sense::click());
                    resp.context_menu(|ui| {
                        if ui.button(crate::i18n::tr("从启动台隐藏")).clicked() {
                            hide_request = Some(entry.path.clone());
                            ui.close();
                        }
                        ui.separator();
                        ui.menu_button(crate::i18n::tr("软件分类"), |ui| {
                            for filter in SoftwareFilter::TABS {
                                let selected = entry.category == filter;
                                if ui.radio(selected, filter.label()).clicked() && !selected {
                                    tag_request = Some((entry.path.clone(), Some(filter)));
                                    ui.close();
                                }
                            }
                            ui.separator();
                            if ui.button(crate::i18n::tr("恢复自动识别")).clicked() {
                                tag_request = Some((entry.path.clone(), None));
                                ui.close();
                            }
                        });
                    });
                    let hovered = resp.hovered();
                    any_hover |= hovered;
                    let selected = sel == i;
                    if resp.clicked() {
                        sel = i;
                        launch = Some(i);
                    }

                    let key = icon_key(entry, icon_px);
                    let appear = (elapsed / 0.14).clamp(0.0, 1.0) * page_fade;
                    // 用户可感知的「这个图标出现了」= 不透明度到 1 且纹理已就位。
                    if appear >= 1.0 && (textures.has_icon(&key) || textures.icon_failed(&key)) {
                        opaque += 1;
                    }
                    let mut p = ui.painter().clone();
                    p.set_opacity(appear);
                    paint_item_selected_fill(
                        &p,
                        &pal,
                        cell.shrink(2.0),
                        CornerRadius::same(crate::ui::tokens::R_MD),
                        selected,
                    );
                    let icon_rect = Rect::from_center_size(
                        egui::pos2(cell.center().x, cell.top() + 8.0 + ICON_PT * 0.5),
                        Vec2::splat(ICON_PT),
                    );
                    if !textures.has_icon(&key) && !textures.icon_failed(&key) {
                        waiting_icon = true;
                    }
                    // 逐图标三时刻：记录首次真正贴上该纹理的帧时刻。
                    if let Some(perf) = perf.as_mut() {
                        if textures.has_icon(&key) && !perf.painted.contains_key(&key) {
                            perf.painted
                                .insert(key.clone(), crate::platform::icons::timeline_us());
                        }
                    }
                    if painted.insert(key.clone()) && !frame_logged {
                        log::debug!(
                            "ICON_TIMING launcher first paint t={}",
                            crate::platform::icons::timeline_us()
                        );
                    }
                    let tex = textures.ensure_shell_icon(
                        &icon_tx,
                        key,
                        entry.path.clone(),
                        entry.is_dir,
                        icon_px,
                        None,
                    );
                    draw_icon(&p, icon_rect, tex, entry.is_dir, &entry.name, &pal);

                    let font = crate::model::label_font_for_icon(ICON_PT);
                    let lines = label_cache.lines(&entry.name, false, TILE_W - 8.0, font, |text| {
                        measure_text_width(ui.painter(), text, font)
                    });
                    let layout = LabelLayout::new(
                        &p,
                        &lines,
                        cell.center().x,
                        icon_rect.bottom() + 4.0,
                        TILE_W - 8.0,
                        font,
                        egui::FontFamily::Proportional,
                        cell.expand(6.0),
                    );
                    layout.paint_outlined(&p, None);
                    paint_item_outline(
                        &p,
                        &pal,
                        cell.shrink(2.0),
                        CornerRadius::same(crate::ui::tokens::R_MD),
                        1.0,
                        ItemStates {
                            selected,
                            hovered,
                            focused: false,
                        },
                    );

                    if x + 1 >= cols {
                        x = 0;
                        y += TILE_H + TILE_GAP;
                    } else {
                        x += 1;
                    }
                }

                // 填充期间连续重绘（60fps 上限）：所有已完成的图标在下一帧一起贴上。
                if waiting_icon {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(16));
                }

                // 页码点：仅普通分页显示；点击可直接跳页。
                if !single_page && page_count > 1 {
                    let spacing = 16.0;
                    let total = (page_count - 1) as f32 * spacing;
                    let y = full.bottom() - 24.0;
                    for i in 0..page_count {
                        let center =
                            egui::pos2(full.center().x - total * 0.5 + i as f32 * spacing, y);
                        let dot = Rect::from_center_size(center, Vec2::splat(24.0));
                        if ui
                            .interact(dot, Id::unique(("launcher-dot", i)), Sense::click())
                            .clicked()
                        {
                            sel = select_on_page(&hit_groups, &pages, page, i, sel, cols);
                            page = i;
                            hit_ui = true;
                        }
                        painter.circle_filled(
                            center,
                            if i == page { 5.0 } else { 3.0 },
                            if i == page {
                                pal.accent
                            } else {
                                Color32::from_white_alpha(90)
                            },
                        );
                    }
                }

                // 加载计时：首帧必须在就位判定之前记录，汇总行才能带上它。
                if let Some(p) = perf.as_mut() {
                    if !p.first_frame_logged {
                        let now = crate::platform::icons::timeline_us();
                        let since = now.saturating_sub(p.open_us);
                        p.first_frame_logged = true;
                        p.first_frame_us = Some(since);
                        log::info!(
                            "LAUNCHER_PERF first_frame t={} since_open_us={} page_items={} count={}",
                            now,
                            since,
                            pages[0].len(),
                            hits.len()
                        );
                    }
                }

                // 加载计时：本帧所有已绘条目是否都已就位（纹理存在或确认失败）。
                if let Some(p) = perf.as_mut() {
                    let now = crate::platform::icons::timeline_us();
                    let since = now.saturating_sub(p.open_us);
                    // 逐帧分布：本帧首屏新贴上的图标数量（不受事件合并影响）。
                    let painted_now = p
                        .page1_keys
                        .iter()
                        .filter(|k| p.painted.contains_key(*k))
                        .count();
                    if painted_now > p.last_page1_painted {
                        if verbose {
                            log::info!(
                                "LAUNCHER_FRAME t={} since_open_us={} page1_painted={} new={}",
                                now,
                                since,
                                painted_now,
                                painted_now - p.last_page1_painted
                            );
                        }
                        p.last_page1_painted = painted_now;
                    }
                    // 真正「看得见」的数量：逐项错峰淡入时它才是用户感知的出现节奏。
                    if opaque > p.last_opaque {
                        p.last_opaque = opaque;
                        if verbose {
                            log::info!(
                                "LAUNCHER_VISIBLE t={} since_open_us={} opaque={} page_items={}",
                                now,
                                since,
                                opaque,
                                range.len()
                            );
                        }
                    }
                    if !p.page_visible_logged && page == 0 && opaque >= range.len() && !range.is_empty()
                    {
                        p.page_visible_logged = true;
                        log::info!(
                            "LAUNCHER_PAGE_VISIBLE t={} since_open_us={} n={}",
                            now,
                            since,
                            range.len()
                        );
                    }
                    if !p.page1_ready_logged
                        && !p.page1_keys.is_empty()
                        && p.page1_keys
                            .iter()
                            .all(|k| textures.has_icon(k) || textures.icon_failed(k))
                    {
                        p.page1_ready_logged = true;
                        p.page1_ready_us = Some(since);
                        let failed = p.page1_keys.iter().filter(|k| !textures.has_icon(k)).count();
                        log::info!(
                            "LAUNCHER_PERF page1_ready t={} since_open_us={} n={} failed={}",
                            now,
                            since,
                            p.page1_keys.len(),
                            failed
                        );
                    }
                    if !p.all_ready_logged
                        && !p.all_keys.is_empty()
                        && p.all_keys
                            .iter()
                            .all(|k| textures.has_icon(k) || textures.icon_failed(k))
                    {
                        p.all_ready_logged = true;
                        p.all_ready_us = Some(since);
                        let failed = p.all_keys.iter().filter(|k| !textures.has_icon(k)).count();
                        let stats = crate::platform::icons::job_stats();
                        let (uploads, upload_us) = ui::upload_stats();
                        let cache = crate::platform::icon_cache::stats();
                        let avg = |sum: u64| sum.checked_div(stats.jobs).unwrap_or(0);
                        log::info!(
                            "LAUNCHER_PERF all_ready t={} since_open_us={} n={} failed={}",
                            now,
                            since,
                            p.all_keys.len(),
                            failed
                        );
                        // 逐图标三时刻（仅首屏，便于分析出现节奏）。
                        if verbose {
                            for k in &p.page1_keys {
                                if let (Some(&d), Some(&u), Some(&pt)) = (
                                    p.done.get(k),
                                    p.uploaded.get(k),
                                    p.painted.get(k),
                                ) {
                                    log::info!(
                                        "LAUNCHER_ICON key={k} done_us={d} upload_us={u} paint_us={pt}"
                                    );
                                }
                            }
                        }
                        log::info!(
                            "LAUNCHER_PERF summary open_us={} first_frame_us={} page1_ready_us={} \
                             all_ready_us={} scan_ms={:.1} index_ms={:.2} jobs={} queue_avg_us={} \
                             queue_max_us={} extract_sum_ms={:.1} extract_max_us={} decode_sum_ms={:.1} \
                             decode_max_us={} job_sum_ms={:.1} job_max_us={} uploads={} upload_cpu_ms={:.2} \
                             cache_hits={} cache_misses={} cache_writes={} cache_read_avg_us={} \
                             cache_read_max_us={} cache_write_avg_us={}",
                            p.open_us,
                            p.first_frame_us.unwrap_or(0),
                            p.page1_ready_us.unwrap_or(0),
                            p.all_ready_us.unwrap_or(0),
                            p.scan_ms.unwrap_or(0.0),
                            p.index_ms.unwrap_or(0.0),
                            stats.jobs,
                            avg(stats.queue_sum_us),
                            stats.queue_max_us,
                            stats.extract_sum_us as f64 / 1000.0,
                            stats.extract_max_us,
                            stats.decode_sum_us as f64 / 1000.0,
                            stats.decode_max_us,
                            stats.total_sum_us as f64 / 1000.0,
                            stats.total_max_us,
                            uploads,
                            upload_us as f64 / 1000.0,
                            cache.hits,
                            cache.misses,
                            cache.writes,
                            cache
                                .read_sum_us
                                .checked_div(cache.hits + cache.misses)
                                .unwrap_or(0),
                            cache.read_max_us,
                            cache.write_sum_us.checked_div(cache.writes).unwrap_or(0)
                        );
                    }
                }

                // 点击空白关闭（搜索框、条目、页码点、分类标签之外）。
                // 右键菜单等弹层打开时不算空白：否则点「软件分类」会被当成点空白而退出启动台。
                if !hit_ui
                    && !any_hover
                    && !ui.ctx().any_popup_open()
                    && ui.input(|i| i.pointer.primary_clicked())
                {
                    close = true;
                }

                if !frame_logged {
                    frame_logged = true;
                    log::info!(
                        "启动台布局：full={}x{} content_w={:.0} cols={} grid_w={:.0} page={}/{} first={} count={} origin_x={:.1} grid_top={} tile={}x{} icon={}",
                        full.width(),
                        full.height(),
                        content_w,
                        cols,
                        grid_w,
                        page + 1,
                        page_count,
                        pages[page].start,
                        hits.len(),
                        grid_left,
                        GRID_TOP,
                        TILE_W,
                        TILE_H,
                        ICON_PT
                    );
                    log::debug!(
                        "ICON_TIMING launcher frame t={} first_paint={}",
                        crate::platform::icons::timeline_us(),
                        painted.len()
                    );
                }
            });

        // 回写状态（视口闭包外，避免与纹理/布局缓存的可变借用冲突）。
        self.launcher_soft = soft;
        if self.launcher_query != query_text {
            self.launcher_query = query_text;
            self.launcher_page = 0;
            self.launcher_sel = 0;
            self.launcher_wheel_accum = 0.0;
            self.launcher_page_changed_at = None;
        } else {
            self.launcher_page = page;
            self.launcher_sel = sel;
            self.launcher_wheel_accum = wheel;
            self.launcher_page_changed_at = page_anim;
        }
        self.launcher_focus_text = false;
        self.launcher_perf_frame_logged = frame_logged;
        self.launcher_perf_painted = painted;
        self.launcher_perf = perf;
        self.launcher_grid_h = self.launcher_grid_h.max(TILE_H);

        if self.launcher_need_focus {
            self.launcher_need_focus = false;
            self.ctx
                .send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Focus);
        }

        if let Some(idx) = launch {
            if let Some(entry) = hits.get(idx).and_then(|&ei| entries.get(ei)) {
                crate::ui::launcher::record_launch(
                    &mut self.cfg.launcher_usage,
                    &entry.path,
                    crate::util::now_secs(),
                );
                self.launcher_usage_rev = self.launcher_usage_rev.wrapping_add(1);
                self.persist();
                self.close_launcher();
                if let Err(err) = crate::ui::launcher::launch(entry) {
                    log::warn!("启动台启动失败：{}（{err}）", entry.path.display());
                    self.toast_msg(format!("启动失败：{err}"));
                }
            }
        }
        if close {
            self.close_launcher();
        }

        // 缓存内容原样放回（排序/命中未变，只是本轮借用被取出）。
        cache.ordered = entries;
        cache.filtered = hits;
        cache.query_hits = query_hits;
        self.launcher_cache = Some(cache);

        if let Some((path, filter)) = tag_request {
            let key = crate::software::tag_key_of(&path);
            match filter {
                Some(class) => {
                    self.cfg.software_tags.insert(key.clone(), class);
                    crate::software::set_tag(key, class);
                }
                None => {
                    self.cfg.software_tags.remove(&key);
                    crate::software::clear_tag(&key);
                }
            }
            self.persist();
            self.refresh_all_boxes();
            self.refresh_launcher_categories();
            let msg = match filter {
                Some(class) => crate::i18n::trf("已标记为「{}」", &[&class.label()]),
                None => crate::i18n::tr("已恢复自动识别").to_string(),
            };
            self.toast_msg(msg);
        }

        if let Some(path) = hide_request {
            let text = path.to_string_lossy().to_string();
            if !self
                .cfg
                .general
                .launcher_hidden
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&text))
            {
                self.cfg.general.launcher_hidden.push(text);
                self.persist();
                log::info!("启动台手动隐藏：{}", path.display());
                // 当前会话立即生效，不必等下一次扫描。
                self.launcher_entries.retain(|e| e.path != path);
                self.launcher_entries_rev = self.launcher_entries_rev.wrapping_add(1);
                self.rebuild_launcher_search();
                self.refresh_launcher_cache();
                self.launcher_sel = self
                    .launcher_sel
                    .min(self.launcher_entries.len().saturating_sub(1));
                self.toast_msg(crate::i18n::tr("已从启动台隐藏，可在设置中恢复").to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{select_on_page, step_selection, StepDir};
    use crate::ui::launcher::Group;
    use std::ops::Range;

    fn groups(spec: &[(Group, usize)]) -> Vec<Group> {
        let mut out = Vec::new();
        for &(g, n) in spec {
            out.extend(std::iter::repeat_n(g, n));
        }
        out
    }

    fn pages(n: usize, per_page: usize) -> Vec<Range<usize>> {
        (0..n)
            .step_by(per_page)
            .map(|start| start..(start + per_page).min(n))
            .collect()
    }

    fn step(
        groups: &[Group],
        pages: &[Range<usize>],
        page: usize,
        index: usize,
        dir: StepDir,
        cols: usize,
    ) -> (usize, usize) {
        step_selection(groups, pages, page, index, dir, cols)
    }

    #[test]
    fn right_and_left_move_inside_row() {
        let g = groups(&[(Group::Apps, 9)]);
        let p = pages(9, 9);
        assert_eq!(step(&g, &p, 0, 0, StepDir::Right, 3), (0, 1));
        assert_eq!(step(&g, &p, 0, 1, StepDir::Right, 3), (0, 2));
        assert_eq!(step(&g, &p, 0, 5, StepDir::Left, 3), (0, 4));
    }

    #[test]
    fn right_at_row_end_crosses_to_next_page_same_row() {
        let g = groups(&[(Group::Apps, 18)]);
        let p = pages(18, 9);
        assert_eq!(step(&g, &p, 0, 2, StepDir::Right, 3), (1, 9));
        assert_eq!(step(&g, &p, 0, 5, StepDir::Right, 3), (1, 12));
        assert_eq!(step(&g, &p, 0, 8, StepDir::Right, 3), (1, 15));
    }

    #[test]
    fn left_at_row_start_crosses_to_previous_page_same_row() {
        let g = groups(&[(Group::Apps, 18)]);
        let p = pages(18, 9);
        assert_eq!(step(&g, &p, 1, 9, StepDir::Left, 3), (0, 2));
        assert_eq!(step(&g, &p, 1, 12, StepDir::Left, 3), (0, 5));
        assert_eq!(step(&g, &p, 1, 15, StepDir::Left, 3), (0, 8));
    }

    #[test]
    fn right_into_short_tail_page_lands_on_last_item() {
        let g = groups(&[(Group::Apps, 11)]);
        let p = pages(11, 9);
        // 尾页只有一行 [9, 10]：第 0 行有内容 → 落到该行最左项。
        assert_eq!(step(&g, &p, 0, 2, StepDir::Right, 3), (1, 9));
        // 尾页没有第 1 行 → 落到该页最后一个条目。
        assert_eq!(step(&g, &p, 0, 5, StepDir::Right, 3), (1, 10));
    }

    #[test]
    fn left_from_tail_page_returns_to_previous_page_same_row() {
        let g = groups(&[(Group::Apps, 11)]);
        let p = pages(11, 9);
        // 尾页第 0 行第 0 列：跨回上一页同一行最右项。
        assert_eq!(step(&g, &p, 1, 9, StepDir::Left, 3), (0, 2));
        // 尾页第 0 行第 1 列：仍在行内，回退一项。
        assert_eq!(step(&g, &p, 1, 10, StepDir::Left, 3), (1, 9));
    }

    #[test]
    fn selection_clamps_at_global_first_and_last() {
        let g = groups(&[(Group::Apps, 18)]);
        let p = pages(18, 9);
        assert_eq!(step(&g, &p, 0, 0, StepDir::Left, 3), (0, 0));
        assert_eq!(step(&g, &p, 0, 0, StepDir::Up, 3), (0, 0));
        assert_eq!(step(&g, &p, 1, 17, StepDir::Right, 3), (1, 17));
        assert_eq!(step(&g, &p, 1, 17, StepDir::Down, 3), (1, 17));
    }

    #[test]
    fn group_title_gap_is_skipped() {
        // 常用 5 项 + 应用 4 项，3 列：第 1 行只剩 2 格，右侧是组标题空位。
        let g = groups(&[(Group::Frequent, 5), (Group::Apps, 4)]);
        let p = pages(9, 9);
        assert_eq!(step(&g, &p, 0, 4, StepDir::Right, 3), (0, 5));
        assert_eq!(step(&g, &p, 0, 5, StepDir::Left, 3), (0, 4));
        // 应用组首项在第 2 行第 0 列，正上方是上一组同列条目。
        assert_eq!(step(&g, &p, 0, 5, StepDir::Up, 3), (0, 3));
        // 向下同列有空位时也跳过。
        assert_eq!(step(&g, &p, 0, 1, StepDir::Down, 3), (0, 4));

        // 常用 4 项 + 应用 5 项：第 1 行只剩 1 格，第 1 列上下都是空位。
        let g2 = groups(&[(Group::Frequent, 4), (Group::Apps, 5)]);
        let p2 = pages(9, 9);
        assert_eq!(step(&g2, &p2, 0, 1, StepDir::Down, 3), (0, 5));
        assert_eq!(step(&g2, &p2, 0, 5, StepDir::Up, 3), (0, 1));
    }

    #[test]
    fn up_and_down_cross_page_in_same_column() {
        let g = groups(&[(Group::Apps, 18)]);
        let p = pages(18, 9);
        assert_eq!(step(&g, &p, 0, 7, StepDir::Down, 3), (1, 10));
        assert_eq!(step(&g, &p, 1, 10, StepDir::Up, 3), (0, 7));
    }

    #[test]
    fn down_into_tail_page_missing_column_lands_on_last_item() {
        let g = groups(&[(Group::Apps, 11)]);
        let p = pages(11, 9);
        // 尾页只有第 0 行：向下列存在 → 同列搬运。
        assert_eq!(step(&g, &p, 0, 6, StepDir::Down, 3), (1, 9));
        // 向下列不存在 → 该页最后一个条目。
        assert_eq!(step(&g, &p, 0, 8, StepDir::Down, 3), (1, 10));
    }

    #[test]
    fn page_flip_keeps_same_cell_then_falls_back_to_last() {
        let g = groups(&[(Group::Apps, 11)]);
        let p = pages(11, 9);
        // 尾页没有第 1 行 → 落到最后一个条目。
        assert_eq!(select_on_page(&g, &p, 0, 1, 4, 3), 10);
        // 回到上一页同一格。
        assert_eq!(select_on_page(&g, &p, 1, 0, 10, 3), 1);

        let full = groups(&[(Group::Apps, 18)]);
        let p2 = pages(18, 9);
        assert_eq!(select_on_page(&full, &p2, 0, 1, 4, 3), 13);
        assert_eq!(select_on_page(&full, &p2, 1, 0, 13, 3), 4);
    }

    #[test]
    fn single_page_right_continues_to_next_row() {
        // 搜索结果单页：最右列不翻页，落到下一行最左项；末项夹住。
        let g = groups(&[(Group::Apps, 5)]);
        let p = pages(5, 5);
        assert_eq!(step(&g, &p, 0, 2, StepDir::Right, 3), (0, 3));
        assert_eq!(step(&g, &p, 0, 4, StepDir::Right, 3), (0, 4));
        assert_eq!(step(&g, &p, 0, 3, StepDir::Left, 3), (0, 2));
    }

    #[test]
    fn page_rows_matches_drawing_after_group_break() {
        // 常用 2 项 + 应用 2 项，3 列：应用从新行左端开始，而不是接在第 1 行。
        let g = groups(&[(Group::Frequent, 2), (Group::Apps, 2)]);
        let p = pages(4, 4);
        assert_eq!(step(&g, &p, 0, 1, StepDir::Right, 3), (0, 2));
        assert_eq!(step(&g, &p, 0, 2, StepDir::Left, 3), (0, 1));
    }

    #[test]
    fn real_4k_layout_crosses_page_at_row_end() {
        // 复刻 4K@150%：145 项、常用 5 项、9 列、两页（0..77 / 77..145）。
        let g = groups(&[(Group::Frequent, 5), (Group::Apps, 140)]);
        let p = pages(145, 77);
        assert_eq!(p, vec![0..77, 77..145]);
        // 应用组第 1 行最右（过滤位置 13）→ 第 2 页同一行最左（86）。
        assert_eq!(step(&g, &p, 0, 13, StepDir::Right, 9), (1, 86));
        // 反向：第 2 页该行最左 ← 第 1 页同行最右。
        assert_eq!(step(&g, &p, 1, 86, StepDir::Left, 9), (0, 13));
    }
}
