//! 设置页：左侧分类大纲 + 右侧分组内容；窗口可缩放，布局随宽度自适应。

use egui::{Align, Layout, RichText, Vec2};

use crate::app::UiAction;
use crate::config::{
    AppConfig, BoxKind, BoxView, GroupTarget, OccupiedDropMode, SortMode, ThemeMode,
};
use crate::model;
use crate::ui::theme::{self, Palette};

/// 左侧大纲宽度（逻辑点，8pt 栅格的整数倍）。
const NAV_W: f32 = 168.0;
/// 窄窗口下不显示侧栏、改为顶部横向分类的阈值。
const NARROW_W: f32 = 640.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cat {
    Appearance,
    Desktop,
    AutoGroup,
    Clipboard,
    Reminder,
    General,
    Hotkeys,
}

impl Cat {
    const ALL: [Cat; 7] = [
        Cat::Appearance,
        Cat::Desktop,
        Cat::AutoGroup,
        Cat::Clipboard,
        Cat::Reminder,
        Cat::General,
        Cat::Hotkeys,
    ];

    fn label(self) -> &'static str {
        match self {
            Cat::Appearance => "外观",
            Cat::Desktop => "桌面整理",
            Cat::AutoGroup => "自动归类",
            Cat::Clipboard => "剪贴板",
            Cat::Reminder => "待办提醒",
            Cat::General => "通用",
            Cat::Hotkeys => "快捷键",
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Cat::Appearance => "主题、动画与盒子底色",
            Cat::Desktop => "图标尺寸、网格、盒子默认值与磁吸",
            Cat::AutoGroup => "新图标归类规则与已关闭盒子",
            Cat::Clipboard => "记录范围、容量与唤出热键",
            Cat::Reminder => "到期提醒与每日时刻",
            Cat::General => "开机自启、启动延迟与数据位置",
            Cat::Hotkeys => "常用操作速查",
        }
    }
}

/// 渲染设置页；直接修改 `cfg`，调用方负责节流保存与副作用。
/// `icon_slider_held` 由图标大小滑杆的按住状态写入，用于推迟图标纹理重解码。
pub(crate) fn show(
    ui: &mut egui::Ui,
    cfg: &mut AppConfig,
    pal: &Palette,
    actions: &mut Vec<UiAction>,
    icon_slider_held: &mut bool,
) {
    let id = ui.scope_id().with("settings-category");
    let mut cat = ui
        .ctx()
        .data(|d| d.get_temp::<Cat>(id))
        .unwrap_or(Cat::Appearance);
    let narrow = ui.available_width() < NARROW_W;

    // 热键冲突横幅：无论当前在哪个分类，都能立刻看到并知道谁会失效。
    if let Some(msg) = hotkey_conflict_banner(cfg) {
        egui::Frame::new()
            .fill(if pal.dark {
                egui::Color32::from_rgb(0x3A, 0x22, 0x24)
            } else {
                egui::Color32::from_rgb(0xFF, 0xEC, 0xEC)
            })
            .stroke(egui::Stroke::new(1.0, theme::DANGER))
            .corner_radius(egui::CornerRadius::same(theme::RADIUS_SM))
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.label(egui::RichText::new(msg).size(12.0).color(theme::DANGER));
            });
        ui.add_space(theme::SPACE);
    }

    if narrow {
        // 窄窗口：分类横排，避免侧栏把内容挤成一条。
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for c in Cat::ALL {
                if ui.selectable_label(cat == c, c.label()).clicked() {
                    cat = c;
                }
            }
        });
        ui.add_space(theme::SPACE);
        ui.separator();
        ui.add_space(theme::SPACE);
        scroll_content(ui, |ui| {
            content(ui, cat, cfg, pal, actions, icon_slider_held);
        });
    } else {
        let h = ui.available_height().max(160.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(NAV_W, h), Layout::top_down(Align::Min), |ui| {
                ui.set_min_width(NAV_W);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add_space(2.0);
                for c in Cat::ALL {
                    let selected = cat == c;
                    let (rect, resp) = ui.allocate_exact_size(
                        Vec2::new(NAV_W - theme::SPACE, theme::space(4.0)),
                        egui::Sense::click(),
                    );
                    if selected {
                        ui.painter().rect_filled(
                            rect,
                            egui::CornerRadius::same(theme::RADIUS_SM),
                            pal.selection,
                        );
                        // 左侧强调条：浅色/深色主题下都能一眼看出当前分类。
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(
                                rect.min + egui::vec2(0.0, theme::space(0.75)),
                                egui::vec2(3.0, rect.height() - theme::space(1.5)),
                            ),
                            egui::CornerRadius::same(2),
                            pal.accent,
                        );
                    } else if resp.hovered() {
                        ui.painter().rect_filled(
                            rect,
                            egui::CornerRadius::same(theme::RADIUS_SM),
                            pal.card_hover,
                        );
                    }
                    ui.painter().text(
                        egui::pos2(rect.left() + theme::space(1.75), rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        c.label(),
                        egui::FontId::proportional(13.0),
                        if selected { pal.text } else { pal.text_dim },
                    );
                    if resp.clicked() {
                        cat = c;
                    }
                    resp.on_hover_text(c.summary());
                }
            });
            ui.add_space(theme::SPACE);
            ui.separator();
            ui.add_space(theme::SPACE);
            ui.vertical(|ui| {
                ui.set_min_width(0.0);
                scroll_content(ui, |ui| {
                    content(ui, cat, cfg, pal, actions, icon_slider_held);
                });
            });
        });
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, cat));
}

fn scroll_content(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let h = ui.available_height().max(120.0);
    egui::ScrollArea::vertical()
        .id_salt("settings_scroll")
        .auto_shrink([false, false])
        .max_height(h)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui);
            // 底部留白：避免最后一行贴着窗口边缘、或被滚动条压住。
            ui.add_space(theme::space(3.0));
        });
}

fn content(
    ui: &mut egui::Ui,
    cat: Cat,
    cfg: &mut AppConfig,
    pal: &Palette,
    actions: &mut Vec<UiAction>,
    icon_slider_held: &mut bool,
) {
    // 滑杆宽度跟随内容区，窄窗口下自动缩短，避免控件被截断。
    ui.spacing_mut().slider_width = (ui.available_width() - 190.0).clamp(80.0, 240.0);
    match cat {
        Cat::Appearance => appearance(ui, cfg, pal),
        Cat::Desktop => desktop(ui, cfg, pal, icon_slider_held),
        Cat::AutoGroup => auto_group(ui, cfg, pal, actions),
        Cat::Clipboard => clipboard(ui, cfg, pal, actions),
        Cat::Reminder => reminder(ui, cfg, pal),
        Cat::General => general(ui, cfg, pal),
        Cat::Hotkeys => hotkeys(ui, cfg, pal),
    }
}

fn appearance(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette) {
    group(ui, pal, "主题", true, |ui| {
        row(ui, pal, "主题模式", |ui| {
            egui::ComboBox::from_id_salt("theme_combo")
                .selected_text(cfg.theme.label())
                .show_ui(ui, |ui| {
                    for mode in ThemeMode::ALL {
                        ui.selectable_value(&mut cfg.theme, mode, mode.label());
                    }
                });
        });
        check(ui, pal, "启用平滑动画", &mut cfg.desktop.animations, true);
        hint(
            ui,
            pal,
            "浅色/深色/跟随系统；动画克制，不影响滚动与拖拽性能。",
        );
    });
    group(ui, pal, "盒子外观", true, |ui| {
        row(ui, pal, "背景不透明度", |ui| {
            let mut opacity = cfg.desktop.box_opacity as u32;
            theme::slider_u32(ui, "box_opacity", pal, &mut opacity, 10..=235, true);
            cfg.desktop.box_opacity = opacity as u8;
            value_label(ui, pal, cfg.desktop.box_opacity.to_string());
        });
        hint(ui, pal, "仅影响盒子背景填充，图标、文字与边框不受影响。");
        row(ui, pal, "默认配色", |ui| {
            ui.color_edit_button_srgb(&mut cfg.desktop.box_defaults.color);
        });
        check(ui, pal, "显示文件名", &mut cfg.desktop.show_labels, true);
    });
}

fn desktop(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette, icon_slider_held: &mut bool) {
    group(ui, pal, "图标与网格", true, |ui| {
        row(ui, pal, "图标大小", |ui| {
            let resp = theme::slider_u32(
                ui,
                "icon_size",
                pal,
                &mut cfg.desktop.icon_size,
                24..=96,
                true,
            );
            value_label(ui, pal, format!("{} px", cfg.desktop.icon_size));
            // 拖动途中只重排、不解码；松开后由 app 的防抖逻辑解码最终尺寸。
            *icon_slider_held = resp.is_pointer_button_down_on() || resp.dragged();
        });
        row(ui, pal, "网格间距", |ui| {
            theme::slider_u32(ui, "spacing", pal, &mut cfg.desktop.spacing, 4..=48, true);
            value_label(ui, pal, format!("{} px", cfg.desktop.spacing));
        });
        row(ui, pal, "图标与文字间距", |ui| {
            theme::slider_f32(
                ui,
                "label_gap",
                pal,
                &mut cfg.desktop.label_gap,
                0.0..=16.0,
                true,
                1.0,
            );
            value_label(ui, pal, format!("{:.0} pt", cfg.desktop.label_gap));
        });
        hint(ui, pal, "逻辑点，随屏幕缩放。");
    });

    group(ui, pal, "新建盒子默认值", true, |ui| {
        row(ui, pal, "默认尺寸", |ui| {
            theme::slider_f32(
                ui,
                "default_w",
                pal,
                &mut cfg.desktop.box_defaults.w,
                240.0..=800.0,
                true,
                10.0,
            );
            value_label(ui, pal, format!("宽 {:.0}", cfg.desktop.box_defaults.w));
            theme::slider_f32(
                ui,
                "default_h",
                pal,
                &mut cfg.desktop.box_defaults.h,
                160.0..=700.0,
                true,
                10.0,
            );
            value_label(ui, pal, format!("高 {:.0}", cfg.desktop.box_defaults.h));
        });
        row(ui, pal, "默认视图", |ui| {
            egui::ComboBox::from_id_salt("default_box_view")
                .selected_text(cfg.desktop.default_box_view.label())
                .show_ui(ui, |ui| {
                    for view in BoxView::ALL {
                        ui.selectable_value(&mut cfg.desktop.default_box_view, view, view.label());
                    }
                });
        });
    });

    group(ui, pal, "桌面行为", true, |ui| {
        row(ui, pal, "桌面图标排序", |ui| {
            egui::ComboBox::from_id_salt("desk_sort")
                .selected_text(cfg.desktop.sort.label())
                .show_ui(ui, |ui| {
                    for mode in SortMode::ALL {
                        ui.selectable_value(&mut cfg.desktop.sort, mode, mode.label());
                    }
                });
        });
        row(ui, pal, "拖到已占格", |ui| {
            for mode in [OccupiedDropMode::Swap, OccupiedDropMode::NewBox] {
                ui.radio_value(&mut cfg.desktop.drop_on_occupied, mode, mode.label());
            }
        });
        hint(
            ui,
            pal,
            "交换：两项互换格子；生成新盒子：在落点新建盒子并收纳两项。",
        );
        row(ui, pal, "接管桌面", |ui| {
            check(
                ui,
                pal,
                "隐藏系统图标",
                &mut cfg.desktop.hide_system_icons,
                true,
            );
        });
        hint(
            ui,
            pal,
            "接管后系统图标层会被隐藏，退出时自动恢复；第三方桌面环境可能无法接管。",
        );
        row(ui, pal, "盒子磁吸", |ui| {
            check(ui, pal, "启用", &mut cfg.desktop.snap_enabled, true);
            theme::slider_u32(
                ui,
                "snap_threshold",
                pal,
                &mut cfg.desktop.snap_threshold,
                0..=40,
                true,
            );
            value_label(ui, pal, format!("{} px", cfg.desktop.snap_threshold));
        });
        hint(
            ui,
            pal,
            "靠近其它盒子或工作区边缘时自动对齐，0 表示关闭吸附。",
        );
    });
}

fn auto_group(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette, actions: &mut Vec<UiAction>) {
    group(ui, pal, "自动归类", true, |ui| {
        check(
            ui,
            pal,
            "新桌面图标自动归类",
            &mut cfg.desktop.auto_group,
            true,
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button("立即整理现有图标").clicked() {
                actions.push(UiAction::AutoGroupAll);
            }
            if ui.button("新建剪贴板盒").clicked() {
                actions.push(UiAction::NewClipBox);
            }
            if ui.button("新建待办盒（可多开）").clicked() {
                actions.push(UiAction::NewTodoBox);
            }
        });
        hint(
            ui,
            pal,
            "首次启动会创建「文件盒子」「目录盒子」；文件盒子内按类型分组连续排列。",
        );
        let has_files = cfg.boxes.iter().any(|b| b.kind == BoxKind::Files);
        let has_dirs = cfg.boxes.iter().any(|b| b.kind == BoxKind::Dirs);
        if !has_files || !has_dirs {
            hint(
                ui,
                pal,
                "缺少分类盒子：请重新开启自动归类或手动新建后重启。",
            );
        }
    });

    group(ui, pal, "大类去向", true, |ui| {
        if cfg.desktop.category_targets.len() < model::CATEGORY_COUNT {
            cfg.desktop
                .category_targets
                .resize(model::CATEGORY_COUNT, GroupTarget::Auto);
        }
        egui::Grid::new("auto_group_rules")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                for i in 0..model::CATEGORY_COUNT {
                    ui.label(model::CATEGORY_LABELS[i]);
                    let target = cfg.desktop.category_targets.get_mut(i).unwrap();
                    egui::ComboBox::from_id_salt(("group_target", i))
                        .selected_text(target.label())
                        .width(110.0)
                        .show_ui(ui, |ui| {
                            for t in GroupTarget::ALL {
                                ui.selectable_value(target, t, t.label());
                            }
                        });
                    ui.end_row();
                }
            });
    });

    group(ui, pal, "已关闭的盒子", false, |ui| {
        let closed: Vec<(usize, String, BoxKind)> = cfg
            .boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.closed)
            .map(|(i, b)| (i, b.name.clone(), b.kind))
            .collect();
        if closed.is_empty() {
            hint(
                ui,
                pal,
                "没有已关闭的盒子；盒子菜单中的「关闭」只隐藏并完整保留内容。",
            );
        }
        for (idx, name, kind) in closed {
            let kind_label = match kind {
                BoxKind::Files => "文件盒",
                BoxKind::Dirs => "目录盒",
                BoxKind::Clipboard => "剪贴板盒",
                BoxKind::Todo => "待办盒",
                BoxKind::Normal => "普通盒",
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("{name}（{kind_label}）"));
                if ui.button("重新打开").clicked() {
                    actions.push(UiAction::ReopenBox(idx));
                }
            });
        }
    });
}

fn clipboard(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette, actions: &mut Vec<UiAction>) {
    group(ui, pal, "记录范围", true, |ui| {
        check(ui, pal, "记录剪贴板内容", &mut cfg.clipboard.enabled, true);
        // 关闭记录后，以下选项进入禁用态（置灰、不可聚焦）。
        let on = cfg.clipboard.enabled;
        check(
            ui,
            pal,
            "选中后自动粘贴（Ctrl+V）",
            &mut cfg.clipboard.auto_paste,
            on,
        );
        check(ui, pal, "记录图片", &mut cfg.clipboard.capture_images, on);
        check(
            ui,
            pal,
            "记录文件列表",
            &mut cfg.clipboard.capture_files,
            on,
        );
        check(
            ui,
            pal,
            "忽略密码管理类应用",
            &mut cfg.clipboard.ignore_password_windows,
            on,
        );
    });
    group(ui, pal, "容量与过滤", true, |ui| {
        let on = cfg.clipboard.enabled;
        row(ui, pal, "最大记录条数", |ui| {
            let mut v = cfg.clipboard.max_items as u32;
            theme::slider_u32(ui, "max_items", pal, &mut v, 20..=2000, on);
            cfg.clipboard.max_items = v as usize;
            value_label(ui, pal, cfg.clipboard.max_items.to_string());
        });
        row(ui, pal, "总容量上限", |ui| {
            let mut mb = (cfg.clipboard.max_bytes / (1024 * 1024)) as u32;
            if theme::slider_u32(ui, "max_mb", pal, &mut mb, 32..=8192, on).changed() {
                cfg.clipboard.max_bytes = mb as u64 * 1024 * 1024;
            }
            value_label(ui, pal, format!("{mb} MB"));
        });
        row(ui, pal, "忽略长文本", |ui| {
            let mut max_chars = cfg.clipboard.max_text_len as u32;
            if theme::slider_u32(ui, "max_chars", pal, &mut max_chars, 1_000..=500_000, on)
                .changed()
            {
                cfg.clipboard.max_text_len = max_chars as usize;
            }
            value_label(ui, pal, format!("{max_chars} 字符"));
        });
        row(ui, pal, "忽略的进程名", |ui| {
            let mut procs = cfg.clipboard.ignored_processes.join(", ");
            if ui
                .add(
                    egui::TextEdit::singleline(&mut procs)
                        .desired_width(240.0)
                        .hint_text("如 keepass.exe, 1password.exe"),
                )
                .changed()
            {
                cfg.clipboard.ignored_processes = procs
                    .split(',')
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
        });
    });
    group(ui, pal, "唤出与清理", true, |ui| {
        let other = cfg.general.launcher_hotkey.clone();
        hotkey_row(
            ui,
            pal,
            "唤出热键",
            "clip_hotkey",
            &mut cfg.clipboard.hotkey,
            &other,
            HotkeyRole::Clipboard,
        );
        hint(
            ui,
            pal,
            "热键需包含至少一个修饰键与一个字母/数字/F1-F24；非法或与启动台相同的组合不会被保存。",
        );
        hint(
            ui,
            pal,
            "搜索、类型筛选、置顶、删除、双击粘贴、暂停、清空均可在剪贴板盒内操作。",
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button("清空历史").clicked() {
                actions.push(UiAction::ClearClipboard);
            }
            hint(ui, pal, "清空全部历史（含置顶项），不可恢复。");
        });
    });
}

fn reminder(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette) {
    group(ui, pal, "到期提醒", true, |ui| {
        check(ui, pal, "启用到期提醒", &mut cfg.reminder.enabled, true);
        row(ui, pal, "到期提醒方式", |ui| {
            egui::ComboBox::from_id_salt("balloon_mode")
                .selected_text(cfg.reminder.balloon.label())
                .show_ui(ui, |ui| {
                    for mode in crate::config::BalloonMode::ALL {
                        ui.selectable_value(&mut cfg.reminder.balloon, mode, mode.label());
                    }
                });
        });
        hint(
            ui,
            pal,
            "自动：顶部灵动岛优先，岛不可用时才弹托盘气泡；总是：两者都发（调试）；不弹气泡：只保留盒内红点。",
        );
        row(ui, pal, "每日提醒时刻", |ui| {
            let mut hour = (cfg.reminder.daily_minute / 60).min(23);
            let mut minute = (cfg.reminder.daily_minute % 60).min(59);
            let hour_changed = ui
                .add(egui::DragValue::new(&mut hour).range(0..=23).suffix(" 时"))
                .changed();
            let minute_changed = ui
                .add(
                    egui::DragValue::new(&mut minute)
                        .range(0..=59)
                        .suffix(" 分"),
                )
                .changed();
            if hour_changed || minute_changed {
                cfg.reminder.daily_minute = hour * 60 + minute;
            }
        });
        row(ui, pal, "提前提醒", |ui| {
            ui.add(
                egui::DragValue::new(&mut cfg.reminder.lead_min)
                    .range(0..=1440)
                    .suffix(" 分钟"),
            );
        });
        row(ui, pal, "稍后提醒", |ui| {
            ui.add(
                egui::DragValue::new(&mut cfg.reminder.snooze_min)
                    .range(1..=240)
                    .suffix(" 分钟"),
            );
        });
        hint(
            ui,
            pal,
            "只设日期的待办在「每日提醒时刻」提醒；「提前提醒」是新建到期时间的默认提前量。",
        );
    });
    group(ui, pal, "灵动岛", true, |ui| {
        check(ui, pal, "启用灵动岛", &mut cfg.island.enabled, true);
        hint(
            ui,
            pal,
            "关闭后岛不再出现：到期提醒按上面的「到期提醒方式」回到托盘气泡，剪贴板事件不再上屏。",
        );
        row(ui, pal, "单条停留", |ui| {
            ui.add(
                egui::DragValue::new(&mut cfg.island.dwell_secs)
                    .range(4..=30)
                    .suffix(" 秒"),
            );
            hint(ui, pal, "合并提示固定 12 秒");
        });
        row(ui, pal, "静默时长", |ui| {
            let resp = ui.add(
                egui::DragValue::new(&mut cfg.island.mute_minutes)
                    .range(5..=240)
                    .suffix(" 分钟"),
            );
            if cfg.island.mute_minutes.is_multiple_of(60) && cfg.island.mute_minutes >= 60 {
                value_label(ui, pal, format!("= {} 小时", cfg.island.mute_minutes / 60));
            }
            resp.on_hover_text("岛内「静默」按钮的时长；期间事件只计数，恢复后合并成 1 条。");
        });
        hint(
            ui,
            pal,
            "静默/全屏等不可见期间的事件只计数，恢复后合并提示 1 条（5 分钟内不重复补）。",
        );
    });
}

fn general(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette) {
    group(ui, pal, "启动", true, |ui| {
        check(ui, pal, "开机自动启动", &mut cfg.general.autostart, true);
        check(
            ui,
            pal,
            "显示桌面整理层",
            &mut cfg.general.show_overlay,
            true,
        );
        check(ui, pal, "输出调试日志", &mut cfg.general.log_debug, true);
        row(ui, pal, "启动延迟", |ui| {
            ui.add(
                egui::DragValue::new(&mut cfg.general.startup_delay_secs)
                    .range(0..=60)
                    .suffix(" 秒"),
            );
            hint(ui, pal, "0 = 关闭");
        });
        hint(
            ui,
            pal,
            "仅开机自启生效：先等桌面（Progman/DefView/任务栏）稳定就绪，再延迟这么久启动，避免登录瞬间抢图标层。",
        );
    });
    group(ui, pal, "数据位置", false, |ui| {
        hint(
            ui,
            pal,
            &format!("配置文件：{}", crate::util::config_path().display()),
        );
        hint(
            ui,
            pal,
            &format!("数据目录：{}", crate::util::data_dir().display()),
        );
        hint(
            ui,
            pal,
            &format!("日志目录：{}", crate::util::log_dir().display()),
        );
    });
}

fn hotkeys(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette) {
    group(ui, pal, "启动台", true, |ui| {
        let other = cfg.clipboard.hotkey.clone();
        hotkey_row(
            ui,
            pal,
            "唤出热键",
            "launcher_hotkey",
            &mut cfg.general.launcher_hotkey,
            &other,
            HotkeyRole::Launcher,
        );
        hint(
            ui,
            pal,
            "启动台铺满工作区、不遮挡任务栏；也可通过托盘菜单「启动台」打开。",
        );
        check(
            ui,
            pal,
            "合并重复项",
            &mut cfg.general.launcher_dedupe,
            true,
        );
        hint(
            ui,
            pal,
            "按目标程序与参数判断，32/64 位不会合并；关闭后恢复全量列出。",
        );
        check(
            ui,
            pal,
            "只显示应用入口（隐藏组件与子功能）",
            &mut cfg.general.launcher_entries_only,
            true,
        );
        hint(
            ui,
            pal,
            "隐藏安装程序 / 设置 / 日志等组件，以及同一应用目录下的子功能；关闭后显示全部条目。",
        );
        if !cfg.general.launcher_hidden.is_empty() {
            ui.add_space(4.0);
            hint(
                ui,
                pal,
                &format!("已手动隐藏 {} 项：", cfg.general.launcher_hidden.len()),
            );
            let mut restore: Option<usize> = None;
            for (i, path) in cfg.general.launcher_hidden.iter().enumerate() {
                let name = std::path::Path::new(path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.clone());
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(name).size(12.0));
                    if ui.small_button("恢复").clicked() {
                        restore = Some(i);
                    }
                });
            }
            if let Some(i) = restore {
                cfg.general.launcher_hidden.remove(i);
            }
            if ui.small_button("全部恢复").clicked() {
                cfg.general.launcher_hidden.clear();
            }
        }
    });
    group(ui, pal, "全部快捷键", true, |ui| {
        let rows = [
            ("Ctrl+Shift+V", "唤出/恢复剪贴板盒（关闭状态会自动重开）"),
            ("Ctrl+Alt+Space", "打开/关闭全屏启动台（可在上方修改）"),
            ("启动台内方向键", "移动选中项；Enter 打开，Esc 退出"),
            ("启动台内输入", "按应用名 / 文件名过滤"),
            ("盒子内左键", "复制该条记录回剪贴板"),
            ("盒子内双击", "粘贴该条记录到前台窗口"),
            ("顶 / 删", "置顶或删除单条记录"),
            ("Ctrl+Z", "撤销粘贴到桌面的文件移动"),
            ("双击图标", "打开文件/文件夹"),
            ("右键图标", "打开、剪切、复制、删除、属性、移出盒子"),
            ("右键盒子", "重命名、配色、折叠、锁定、排序、删除"),
            ("双击盒子标题", "重命名盒子"),
            ("托盘左键", "显示剪贴板盒"),
            (
                "托盘右键",
                "显示/隐藏整理层、暂停记录、设置、新建盒子、退出",
            ),
        ];
        egui::Grid::new("hotkeys_grid")
            .num_columns(2)
            .spacing([18.0, 8.0])
            .show(ui, |ui| {
                for (key, desc) in rows {
                    ui.label(RichText::new(key).strong().color(pal.text));
                    ui.label(RichText::new(desc).color(pal.text_dim));
                    ui.end_row();
                }
            });
    });
}

/// 可折叠分组卡片：分组内容放进双层阴影卡片，展开/收起用 egui 自带属性动画。
fn group(
    ui: &mut egui::Ui,
    pal: &Palette,
    title: &str,
    default_open: bool,
    add: impl FnOnce(&mut egui::Ui),
) {
    theme::group_card(ui, pal, |ui| {
        egui::CollapsingHeader::new(RichText::new(title).size(13.5).strong().color(pal.accent))
            .id_salt(title)
            .default_open(default_open)
            .show(ui, |ui| {
                ui.add_space(theme::SPACE * 0.5);
                add(ui);
                ui.add_space(theme::SPACE * 0.5);
            });
    });
    ui.add_space(theme::SPACE);
}

/// 标签 + 控件一行；窗口变窄时自动换行，避免控件被截断。
fn row(ui: &mut egui::Ui, pal: &Palette, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.allocate_ui_with_layout(
            Vec2::new(104.0, 20.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.label(RichText::new(label).size(12.5).color(pal.text));
            },
        );
        add(ui);
    });
}

fn hint(ui: &mut egui::Ui, pal: &Palette, text: &str) {
    ui.label(RichText::new(text).size(11.5).color(pal.text_dim));
}

/// 滑杆右侧的当前值。
fn value_label(ui: &mut egui::Ui, pal: &Palette, text: impl Into<String>) {
    ui.label(RichText::new(text.into()).size(11.5).color(pal.text_dim));
}

/// 开关行：自绘开关 + 可点击文字，支持键盘（Tab 聚焦、空格/回车切换）与禁用态。
fn check(
    ui: &mut egui::Ui,
    pal: &Palette,
    label: &str,
    value: &mut bool,
    enabled: bool,
) -> egui::Response {
    let mut toggled = false;
    let resp = ui.horizontal(|ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.x = theme::SPACE;
        let text_color = if enabled { pal.text } else { pal.text_dim };
        let label_resp = ui.add(
            egui::Label::new(RichText::new(label).size(12.5).color(text_color)).sense(if enabled {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            }),
        );
        if enabled && label_resp.clicked() {
            *value = !*value;
            toggled = true;
        }
        let mut sw = ui
            .with_layout(Layout::right_to_left(Align::Center), |ui| {
                theme::switch(ui, label, pal, value, enabled)
            })
            .inner;
        if toggled {
            sw.mark_changed();
        }
        sw
    });
    resp.inner
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HotkeyRole {
    Clipboard,
    Launcher,
}

/// 两项热键完全相同时返回提示（用于设置页顶部横幅）。
fn hotkey_conflict_banner(cfg: &AppConfig) -> Option<String> {
    let clip = crate::config::parse_hotkey(&cfg.clipboard.hotkey)?;
    let launch = crate::config::parse_hotkey(&cfg.general.launcher_hotkey)?;
    (clip == launch).then(|| {
        "热键冲突：剪贴板与启动台热键相同。剪贴板先注册，启动台热键会静默失效；请在「剪贴板」或「快捷键」中改成不同组合。"
            .to_string()
    })
}

/// 校验热键并返回可读的冲突说明（`None` 表示可以保存）。
///
/// 两处热键都走 `RegisterHotKey`：剪贴板先注册，启动台后注册，因此组合完全相同时
/// 启动台必然静默失败。这里直接阻止保存该组合，并在界面上说明谁会失效。
fn hotkey_issue(role: HotkeyRole, value: &str, other: &str) -> Option<String> {
    let Some(parsed) = crate::config::parse_hotkey(value) else {
        return Some("格式无效：需包含一个字母/数字/F1-F24，例如 Ctrl+Shift+V".into());
    };
    if let Some(other_parsed) = crate::config::parse_hotkey(other) {
        if parsed == other_parsed {
            return Some(
                "与另一项热键完全相同：剪贴板先注册、启动台后注册，启动台热键会静默失效；请改成不同组合"
                    .into(),
            );
        }
    }
    if !parsed.0 && !parsed.1 && !parsed.2 && !parsed.3 {
        return Some("必须包含至少一个修饰键（Ctrl/Alt/Shift/Win），否则会抢占全局按键".into());
    }
    if role == HotkeyRole::Launcher {
        if parsed.3 && !parsed.0 && !parsed.1 && !parsed.2 && parsed.4 == "D" {
            return Some("与系统 Win+D（显示桌面）冲突，该组合由系统保留，无法注册".into());
        }
        if parsed.4 == "SPACE" && !parsed.0 && !parsed.1 {
            return Some("与空格预览钩子冲突：请加入 Ctrl 或 Alt 修饰键".into());
        }
    }
    None
}

/// 热键输入框：即时校验，冲突/非法时标红且**不写入配置**（阻止保存该组合）。
fn hotkey_row(
    ui: &mut egui::Ui,
    pal: &Palette,
    label: &str,
    draft_id: &'static str,
    value: &mut String,
    other: &str,
    role: HotkeyRole,
) {
    let id = ui.scope_id().with((draft_id, "draft"));
    let mut draft = ui
        .ctx()
        .data(|d| d.get_temp::<String>(id))
        .unwrap_or_else(|| value.clone());
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = theme::SPACE;
        ui.allocate_ui_with_layout(
            Vec2::new(104.0, 20.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.label(RichText::new(label).size(12.5).color(pal.text));
            },
        );
        ui.add(
            egui::TextEdit::singleline(&mut draft)
                .desired_width(150.0)
                .hint_text("Ctrl+Alt+Space"),
        );
        if hotkey_issue(role, &draft, other).is_some() {
            ui.label(
                RichText::new("冲突")
                    .size(11.5)
                    .strong()
                    .color(theme::DANGER),
            );
        }
    });
    match hotkey_issue(role, &draft, other) {
        Some(msg) => {
            ui.label(RichText::new(msg).size(11.5).color(theme::DANGER));
        }
        None => {
            if draft != *value {
                *value = draft.clone();
            }
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, draft));
}

#[cfg(test)]
mod tests {
    use super::{hotkey_issue, HotkeyRole};

    #[test]
    fn identical_hotkeys_are_rejected_and_name_the_loser() {
        let msg = hotkey_issue(HotkeyRole::Launcher, "Ctrl+Shift+V", "ctrl+shift+v").unwrap();
        assert!(msg.contains("启动台"));
        assert!(hotkey_issue(HotkeyRole::Clipboard, "Ctrl+Shift+V", "Ctrl+Shift+V").is_some());
    }

    #[test]
    fn launcher_hotkey_rejects_bare_and_reserved_combos() {
        assert!(hotkey_issue(HotkeyRole::Launcher, "Space", "").is_some());
        assert!(hotkey_issue(HotkeyRole::Launcher, "Win+D", "").is_some());
        assert!(hotkey_issue(HotkeyRole::Launcher, "Shift+Space", "").is_some());
        assert!(hotkey_issue(HotkeyRole::Launcher, "Ctrl+Alt+Space", "").is_none());
        assert!(hotkey_issue(HotkeyRole::Launcher, "Ctrl+Win+F1", "").is_none());
    }

    #[test]
    fn invalid_hotkey_is_reported() {
        assert!(hotkey_issue(HotkeyRole::Clipboard, "Ctrl+", "").is_some());
        assert!(hotkey_issue(HotkeyRole::Clipboard, "Ctrl+A+B", "").is_some());
        assert!(hotkey_issue(HotkeyRole::Clipboard, "Ctrl+Shift+V", "Ctrl+Shift+C").is_none());
    }

    /// UI 级集成测试：真实渲染整页设置（深浅两套主题），确认不会 panic、
    /// 有实际绘制输出，且预置的热键冲突不会被写回配置。
    #[test]
    fn settings_page_renders_headless_in_both_themes() {
        for dark in [true, false] {
            let ctx = egui::Context::default();
            crate::ui::theme::apply(&ctx, dark);
            let mut cfg = crate::config::AppConfig::default();
            cfg.clipboard.hotkey = "Ctrl+Shift+V".into();
            cfg.general.launcher_hotkey = "Ctrl+Shift+V".into();
            let snapshot = cfg.clone();
            let mut actions = Vec::new();
            let mut held = false;
            let pal = crate::ui::theme::palette(dark);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                super::show(ui, &mut cfg, &pal, &mut actions, &mut held);
            });
            // 无渲染后端：显式丢弃字体纹理增量，避免 epaint 在 Drop 时 panic。
            output.textures_delta.clear();
            assert!(!output.shapes.is_empty(), "设置页应产生绘制输出");
            assert_eq!(cfg, snapshot, "冲突热键组合不得被写回配置");
            assert_ne!(pal.window_bg, pal.text, "表面色与文字色必须有对比");
        }
    }
}
