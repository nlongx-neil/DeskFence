//! 设置页：左侧分类大纲 + 右侧分组内容；窗口可缩放，布局随宽度自适应。

use std::sync::atomic::{AtomicBool, Ordering};

use egui::{Align, Layout, RichText, Vec2};

use crate::app::{ClockAnchor, UiAction};
use crate::config::{
    split_countdown, AppConfig, BoxKind, BoxView, ClockStyle, CountdownItem, DialStyle,
    DigitalSkin, GroupTarget, HandStyle, LanguageMode, OccupiedDropMode, PetAnimMode, SortMode,
    ThemeMode, TickStyle, CLOCK_ALPHA_MIN, CLOCK_SIZE_RANGE, COUNTDOWN_MAX, COUNTDOWN_PRESETS,
};
use crate::model;
use crate::ui::icons::{self, Icon};
use crate::ui::theme::{self, Palette};

/// 快捷键录制过程中按下的 Esc：由设置页消费，避免同时关闭整个设置窗口。
static HOTKEY_ESCAPE_CONSUMED: AtomicBool = AtomicBool::new(false);

/// 设置窗口关闭 Esc 前先询问：快捷键录制是否已经消费了这一下 Esc。
pub fn take_hotkey_escape() -> bool {
    HOTKEY_ESCAPE_CONSUMED.swap(false, Ordering::Relaxed)
}

/// 左侧大纲宽度（逻辑点，8pt 栅格的整数倍）。
const NAV_W: f32 = 168.0;
/// 窄窗口下不显示侧栏、改为顶部横向分类的阈值。
const NARROW_W: f32 = 640.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cat {
    Appearance,
    Desktop,
    AutoGroup,
    Launcher,
    Clipboard,
    Screenshot,
    Clock,
    Countdown,
    Pet,
    Reminder,
    Hotkeys,
    General,
}

impl Cat {
    /// 顺序按使用直觉排列：先桌面本体与整理，再常用工具（启动台/剪贴板/截图），
    /// 然后是桌面组件（时钟/倒计时/宠物）与提醒，最后是快捷键与通用设置。
    const ALL: [Cat; 12] = [
        Cat::Appearance,
        Cat::Desktop,
        Cat::AutoGroup,
        Cat::Launcher,
        Cat::Clipboard,
        Cat::Screenshot,
        Cat::Clock,
        Cat::Countdown,
        Cat::Pet,
        Cat::Reminder,
        Cat::Hotkeys,
        Cat::General,
    ];

    fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            Cat::Appearance => "外观",
            Cat::Desktop => "桌面整理",
            Cat::AutoGroup => "自动归类",
            Cat::Launcher => "启动台",
            Cat::Clipboard => "剪贴板",
            Cat::Screenshot => "截图与贴图",
            Cat::Clock => "桌面时钟",
            Cat::Countdown => "桌面倒计时",
            Cat::Pet => "桌面宠物",
            Cat::Reminder => "待办提醒",
            Cat::Hotkeys => "快捷键",
            Cat::General => "通用",
        })
    }

    fn summary(self) -> &'static str {
        crate::i18n::tr(match self {
            Cat::Appearance => "主题、动画与盒子底色",
            Cat::Desktop => "图标尺寸、网格、盒子默认值与磁吸",
            Cat::AutoGroup => "新图标归类规则与已关闭盒子",
            Cat::Launcher => "合并重复项、只显示应用入口与隐藏项",
            Cat::Clipboard => "记录范围、容量与清理",
            Cat::Screenshot => "截图、标注、贴图与文字识别",
            Cat::Clock => "数字/指针样式、颜色、透明度与位置",
            Cat::Countdown => "多个倒计时：快速新建、暂停与外观",
            Cat::Pet => "宠物图片、动效、点击提示与到期承接",
            Cat::Reminder => "到期提醒与每日时刻",
            Cat::Hotkeys => "全局热键绑定与全部快捷键速查",
            Cat::General => "开机自启、启动延迟与数据位置",
        })
    }

    /// 左侧大纲的矢量图标：16px 网格、1.5px 线宽，与标题栏按钮同一套语言。
    fn icon(self) -> Icon {
        match self {
            Cat::Appearance => Icon::Palette,
            Cat::Desktop => Icon::Grid,
            Cat::AutoGroup => Icon::Folder,
            Cat::Launcher => Icon::Play,
            Cat::Clipboard => Icon::Clipboard,
            Cat::Screenshot => Icon::Pin,
            Cat::Clock => Icon::Clock,
            Cat::Countdown => Icon::Hourglass,
            Cat::Pet => Icon::Paw,
            Cat::Reminder => Icon::Bell,
            Cat::Hotkeys => Icon::Keyboard,
            Cat::General => Icon::Sliders,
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
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    let (icon_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(icons::NAV_GLYPH), egui::Sense::hover());
                    icons::paint(ui.painter(), icon_rect, Icon::Warning, theme::DANGER);
                    ui.add_space(theme::space(0.5));
                    ui.add(
                        egui::Label::new(egui::RichText::new(msg).size(12.0).color(theme::DANGER))
                            .wrap(),
                    );
                });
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
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.add_space(4.0);
                for c in Cat::ALL {
                    let selected = cat == c;
                    let (rect, resp) = ui.allocate_exact_size(
                        Vec2::new(NAV_W - theme::SPACE, 36.0),
                        egui::Sense::click(),
                    );
                    if selected {
                        ui.painter().rect_filled(
                            rect,
                            egui::CornerRadius::same(theme::RADIUS_SM),
                            crate::ui::tokens::with_alpha(pal.accent, 26),
                        );
                        // 左侧强调条：2px、r4，深浅主题下都能一眼看出当前分类。
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(
                                rect.min + egui::vec2(0.0, theme::space(0.5)),
                                egui::vec2(2.0, rect.height() - theme::space(1.0)),
                            ),
                            egui::CornerRadius::same(crate::ui::tokens::R_XS),
                            pal.accent,
                        );
                    } else if resp.hovered() {
                        ui.painter().rect_filled(
                            rect,
                            egui::CornerRadius::same(theme::RADIUS_SM),
                            crate::ui::tokens::hover_layer(pal.dark),
                        );
                    }
                    let color = if selected { pal.text } else { pal.text_dim };
                    icons::paint(
                        ui.painter(),
                        egui::Rect::from_center_size(
                            egui::pos2(rect.left() + theme::space(2.75), rect.center().y),
                            Vec2::splat(icons::NAV_GLYPH),
                        ),
                        c.icon(),
                        color,
                    );
                    let font = if selected {
                        egui::FontId::new(12.5, egui::FontFamily::Name("zh_bold".into()))
                    } else {
                        egui::FontId::proportional(12.5)
                    };
                    ui.painter().text(
                        egui::pos2(rect.left() + theme::space(5.0), rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        c.label(),
                        font,
                        color,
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
    // 离开快捷键页时结束录制，避免钩子继续吞键。
    if cat != Cat::Hotkeys {
        stop_hotkey_capture(ui.ctx());
    }
    match cat {
        Cat::Appearance => appearance(ui, cfg, pal),
        Cat::Desktop => desktop(ui, cfg, pal, icon_slider_held),
        Cat::AutoGroup => auto_group(ui, cfg, pal, actions),
        Cat::Launcher => launcher(ui, cfg, pal),
        Cat::Clipboard => clipboard(ui, cfg, pal, actions),
        Cat::Screenshot => screenshot(ui, cfg, pal),
        Cat::Clock => clock(ui, cfg, pal, actions),
        Cat::Countdown => countdown(ui, cfg, pal),
        Cat::Pet => pet(ui, cfg, pal, actions),
        Cat::Reminder => reminder(ui, cfg, pal),
        Cat::Hotkeys => hotkeys(ui, cfg, pal),
        Cat::General => general(ui, cfg, pal),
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
            theme::slider_u32(
                ui,
                "spacing",
                pal,
                &mut cfg.desktop.spacing,
                crate::config::DESKTOP_SPACING_MIN..=crate::config::DESKTOP_SPACING_MAX,
                true,
            );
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
        row(ui, pal, "默认宽度", |ui| {
            theme::slider_f32(
                ui,
                "default_w",
                pal,
                &mut cfg.desktop.box_defaults.w,
                240.0..=800.0,
                true,
                10.0,
            );
            value_label(
                ui,
                pal,
                crate::i18n::trf("宽 {}", &[&format!("{:.0}", cfg.desktop.box_defaults.w)]),
            );
        });
        row(ui, pal, "默认高度", |ui| {
            theme::slider_f32(
                ui,
                "default_h",
                pal,
                &mut cfg.desktop.box_defaults.h,
                160.0..=700.0,
                true,
                10.0,
            );
            value_label(
                ui,
                pal,
                crate::i18n::trf("高 {}", &[&format!("{:.0}", cfg.desktop.box_defaults.h)]),
            );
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
        });
        row(ui, pal, "磁吸距离", |ui| {
            theme::slider_u32(
                ui,
                "snap_threshold",
                pal,
                &mut cfg.desktop.snap_threshold,
                0..=40,
                cfg.desktop.snap_enabled,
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

/// 桌面时钟：位置与尺寸、样式选择，以及当前样式专属的外观设置。
fn clock(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette, actions: &mut Vec<UiAction>) {
    // 共用区：位置与尺寸不分样式，三种样式都从这里调整，且始终排在最上面。
    group(ui, pal, "位置与尺寸", true, |ui| {
        let on = cfg.clock.enabled;
        row(ui, pal, "大小", |ui| {
            theme::slider_f32(
                ui,
                "clock_size",
                pal,
                &mut cfg.clock.size,
                CLOCK_SIZE_RANGE,
                on,
                10.0,
            );
            value_label(ui, pal, format!("{:.0} px", cfg.clock.size));
        });
        row(ui, pal, "快速定位", |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                for line in ClockAnchor::GRID {
                    ui.horizontal(|ui| {
                        for anchor in line {
                            let button =
                                egui::Button::new(RichText::new(anchor.label()).size(11.5))
                                    .min_size(Vec2::new(58.0, 24.0));
                            if ui.add_enabled(on, button).clicked() {
                                actions.push(UiAction::ClockSnap(anchor));
                            }
                        }
                    });
                }
            });
        });
        hint(
            ui,
            pal,
            "也可以直接在桌面上拖动时钟微调位置，松开即保存；九宫格以时钟当前所在屏幕的工作区为基准，点击立即生效，结果始终落在工作区内，不会被任务栏压住。",
        );
    });

    // 开关、样式选择与该样式的全部选项合并在同一张卡片里；三种样式结构一致。
    group(ui, pal, "桌面时钟", true, |ui| {
        let on = cfg.clock.enabled;
        check(ui, pal, "显示桌面时钟", &mut cfg.clock.enabled, true);
        row(ui, pal, "样式", |ui| {
            egui::ComboBox::from_id_salt("clock_style")
                .selected_text(cfg.clock.style.label())
                .show_ui(ui, |ui| {
                    for style in ClockStyle::ALL {
                        ui.selectable_value(&mut cfg.clock.style, style, style.label());
                    }
                });
        });
        hint(
            ui,
            pal,
            "切换样式后本卡片内的选项随之切换，位置与尺寸保持共用。",
        );

        // 以下选项随样式互斥出现，不另起卡片，避免空卡片与重复项。
        match cfg.clock.style {
            ClockStyle::Digital => {
                row(ui, pal, "数字皮肤", |ui| {
                    egui::ComboBox::from_id_salt("clock_digital_skin")
                        .selected_text(cfg.clock.digital_skin.label())
                        .show_ui(ui, |ui| {
                            for skin in DigitalSkin::ALL {
                                ui.selectable_value(
                                    &mut cfg.clock.digital_skin,
                                    skin,
                                    skin.label(),
                                );
                            }
                        });
                });
                check(ui, pal, "显示秒", &mut cfg.clock.show_seconds, on);
                check(ui, pal, "显示日期", &mut cfg.clock.show_date, on);
                clock_opacity_color(ui, cfg, pal);
                hint(
                    ui,
                    pal,
                    "字号只由高度决定；显示秒时保持时/分字号不变，组件整体向右加宽。贴右边缘时向左扩展，不会裁掉秒位；开关秒位是即时重排，不做补间。",
                );
            }
            ClockStyle::Analog => {
                row(ui, pal, "表盘材质", |ui| {
                    egui::ComboBox::from_id_salt("clock_dial")
                        .selected_text(cfg.clock.dial.label())
                        .show_ui(ui, |ui| {
                            for style in DialStyle::ALL {
                                ui.selectable_value(&mut cfg.clock.dial, style, style.label());
                            }
                        });
                });
                row(ui, pal, "表盘刻度", |ui| {
                    egui::ComboBox::from_id_salt("clock_ticks")
                        .selected_text(cfg.clock.ticks.label())
                        .show_ui(ui, |ui| {
                            for style in TickStyle::ALL {
                                ui.selectable_value(&mut cfg.clock.ticks, style, style.label());
                            }
                        });
                });
                row(ui, pal, "表针材质", |ui| {
                    egui::ComboBox::from_id_salt("clock_hands")
                        .selected_text(cfg.clock.hands.label_for(cfg.clock.dial))
                        .show_ui(ui, |ui| {
                            for style in HandStyle::ALL {
                                let matched = style == cfg.clock.dial.matching_hands();
                                let text = if matched {
                                    cfg.clock.dial.label().to_owned()
                                } else if let Some(borrower) = style.shared_with() {
                                    crate::i18n::trf(
                                        "{}（与{}共用）",
                                        &[&style.label(), &borrower.label()],
                                    )
                                } else {
                                    style.label().to_owned()
                                };
                                let resp = ui.selectable_value(&mut cfg.clock.hands, style, text);
                                if let Some(borrower) = style.shared_with() {
                                    resp.on_hover_text(crate::i18n::trf(
                                        "「{}」与「{}」共用同一针型",
                                        &[&style.label(), &borrower.label()],
                                    ));
                                }
                            }
                        });
                });
                row(ui, pal, "成套搭配", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                        for style in DialStyle::ALL {
                            let active = cfg.clock.dial == style
                                && cfg.clock.hands == style.matching_hands();
                            let button = egui::Button::new(RichText::new(style.label()).size(11.5))
                                .min_size(Vec2::new(52.0, 24.0))
                                .selected(active);
                            if ui.add_enabled(on, button).clicked() {
                                cfg.clock.dial = style;
                                cfg.clock.hands = style.matching_hands();
                            }
                        }
                    });
                });
                check(ui, pal, "显示秒", &mut cfg.clock.show_seconds, on);
                check(ui, pal, "显示日期", &mut cfg.clock.show_date, on);
                clock_opacity_color(ui, cfg, pal);
                hint(
                    ui,
                    pal,
                    "颜色与不透明度对所有材质生效；浅色盘面会自动把指针压暗、深色盘面自动提亮以保证可读（保留色相），秒针改用材质强调色。木纹/皮革/钢面/纸色/霓虹灯管等固有材质色不随所选颜色改变。",
                );
                hint(
                    ui,
                    pal,
                    "表盘与表针可分别选择，也可用「成套搭配」一键同风格；「表盘刻度」对全部指针材质生效。表针按所属表盘命名、顺序与表盘一致；玻璃、纸质、霓虹、阴阳鱼复用对应针型。",
                );
                hint(
                    ui,
                    pal,
                    "关闭「显示秒」时只在整分钟刷新，指针同样按分更新，空闲不持续重绘。",
                );
            }
            ClockStyle::Flip => {
                check(ui, pal, "显示秒", &mut cfg.clock.show_seconds, on);
                check(ui, pal, "显示日期", &mut cfg.clock.show_date, on);
                clock_opacity_color(ui, cfg, pal);
                hint(
                    ui,
                    pal,
                    "显示秒时保持时/分卡片尺寸不变，只把组件整体向右加宽；贴右边缘时向左扩展。日期行固定在卡片组下方。",
                );
                hint(
                    ui,
                    pal,
                    "翻页时长固定 320ms，只翻数值变化的那一位；空闲仍按时间边界重绘，仅翻页期间补帧。",
                );
            }
        }
    });
}

/// 时钟卡片里当前样式共用的一对控件：不透明度与颜色。
fn clock_opacity_color(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette) {
    let on = cfg.clock.enabled;
    row(ui, pal, "不透明度", |ui| {
        let mut alpha = u32::from(cfg.clock.alpha);
        theme::slider_u32(
            ui,
            "clock_alpha",
            pal,
            &mut alpha,
            u32::from(CLOCK_ALPHA_MIN)..=255,
            on,
        );
        cfg.clock.alpha = alpha as u8;
        value_label(ui, pal, cfg.clock.alpha.to_string());
    });
    row(ui, pal, "颜色", |ui| {
        ui.color_edit_button_srgb(&mut cfg.clock.color);
    });
}

/// 桌面倒计时：快速新建常用时长、统一外观与现有实例管理。
fn countdown(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette) {
    let now = crate::reminder::scheduler::now_secs();
    let at_max = cfg.countdown.items.len() >= COUNTDOWN_MAX;

    group(ui, pal, "快速新建", true, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
            for minutes in COUNTDOWN_PRESETS {
                let button = egui::Button::new(
                    RichText::new(crate::i18n::trf("{} 分钟", &[&minutes])).size(11.5),
                )
                .min_size(Vec2::new(64.0, 24.0));
                if ui.add_enabled(!at_max, button).clicked() {
                    cfg.countdown
                        .items
                        .push(CountdownItem::new("", minutes, now));
                }
            }
        });
        let id = ui.scope_id().with("countdown_new");
        let mut draft = ui
            .ctx()
            .data(|d| d.get_temp::<(String, u32)>(id))
            .unwrap_or_default();
        row(ui, pal, "自定义", |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut draft.0)
                    .desired_width(120.0)
                    .hint_text("标题（如：距离下班还有）"),
            );
            ui.add(
                egui::DragValue::new(&mut draft.1)
                    .range(1..=1440)
                    .suffix(" 分钟"),
            );
            if ui.add_enabled(!at_max, egui::Button::new("新建")).clicked() {
                let title = draft.0.trim();
                let title = if title.is_empty() {
                    format!("{} 分钟", draft.1)
                } else {
                    title.to_string()
                };
                cfg.countdown
                    .items
                    .push(CountdownItem::new(title, draft.1, now));
                draft.0.clear();
            }
        });
        ui.ctx().data_mut(|d| d.insert_temp(id, draft));
        hint(
            ui,
            pal,
            &crate::i18n::trf(
                "标题可写成「距离下班还有」这类措辞，显示在卡片上方；留空则只显示卡片。最多同时 {} 个；到零后保持显示，点击组件可重新开始。",
                &[&COUNTDOWN_MAX],
            ),
        );
    });

    group(ui, pal, "外观", true, |ui| {
        row(ui, pal, "大小", |ui| {
            theme::slider_f32(
                ui,
                "countdown_size",
                pal,
                &mut cfg.countdown.size,
                CLOCK_SIZE_RANGE,
                true,
                10.0,
            );
            value_label(ui, pal, format!("{:.0} px", cfg.countdown.size));
        });
        row(ui, pal, "不透明度", |ui| {
            let mut alpha = u32::from(cfg.countdown.alpha);
            theme::slider_u32(
                ui,
                "countdown_alpha",
                pal,
                &mut alpha,
                u32::from(CLOCK_ALPHA_MIN)..=255,
                true,
            );
            cfg.countdown.alpha = alpha as u8;
            value_label(ui, pal, cfg.countdown.alpha.to_string());
        });
        row(ui, pal, "颜色", |ui| {
            ui.color_edit_button_srgb(&mut cfg.countdown.color);
        });
        hint(
            ui,
            pal,
            "所有倒计时共用颜色、透明度与大小；每个实例的位置单独记忆，可拖动到任意屏幕。",
        );
    });

    if !cfg.countdown.items.is_empty() {
        let mut remove = None;
        group(ui, pal, "现有倒计时", true, |ui| {
            for (i, item) in cfg.countdown.items.iter_mut().enumerate() {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    // 标题可随时改（例如「距离下班还有」）；留空时桌面上只显示数字卡片。
                    ui.add(
                        egui::TextEdit::singleline(&mut item.title)
                            .id_salt(("countdown_title", i))
                            .desired_width(150.0)
                            .hint_text("自定义标题"),
                    );
                    let remaining = item.remaining_at(now);
                    let (d, hh, mm, ss) = split_countdown(remaining);
                    let hms = format!("{hh:02}:{mm:02}:{ss:02}");
                    let clock = if d > 0 {
                        crate::i18n::trf("{} 天 {}", &[&d, &hms])
                    } else {
                        hms
                    };
                    let state = if remaining == 0 {
                        crate::i18n::tr("已结束").to_string()
                    } else if item.is_running() {
                        crate::i18n::trf("剩 {}", &[&clock])
                    } else {
                        crate::i18n::trf("已暂停 · 剩 {}", &[&clock])
                    };
                    ui.label(RichText::new(state).size(11.5).color(pal.text_dim));
                    if remaining > 0
                        && ui
                            .small_button(crate::i18n::tr(if item.is_running() {
                                "暂停"
                            } else {
                                "继续"
                            }))
                            .clicked()
                    {
                        if item.is_running() {
                            item.pause(now);
                        } else {
                            item.resume(now);
                        }
                    }
                    if ui.small_button(crate::i18n::tr("重开")).clicked() {
                        item.restart(now);
                    }
                    if ui.small_button(crate::i18n::tr("删除")).clicked() {
                        remove = Some(i);
                    }
                });
            }
        });
        if let Some(i) = remove {
            cfg.countdown.items.remove(i);
        }
    }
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
            if ui.button(crate::i18n::tr("立即整理现有图标")).clicked() {
                actions.push(UiAction::AutoGroupAll);
            }
            ui.menu_button(crate::i18n::tr("新建分类盒子"), |ui| {
                if ui.button(crate::i18n::tr("文件盒子")).clicked() {
                    actions.push(UiAction::NewBoxKind(BoxKind::Files));
                    ui.close();
                }
                if ui.button(crate::i18n::tr("目录盒子")).clicked() {
                    actions.push(UiAction::NewBoxKind(BoxKind::Dirs));
                    ui.close();
                }
                if ui.button(crate::i18n::tr("快捷方式盒子")).clicked() {
                    actions.push(UiAction::NewBoxKind(BoxKind::Shortcuts));
                    ui.close();
                }
            });
            if ui.button(crate::i18n::tr("新建剪贴板盒")).clicked() {
                actions.push(UiAction::NewClipBox);
            }
            if ui.button(crate::i18n::tr("新建待办盒（可多开）")).clicked() {
                actions.push(UiAction::NewTodoBox);
            }
        });
        hint(
            ui,
            pal,
            "首次启动会创建「文件盒子」「目录盒子」；快捷方式（.lnk）在自动归类时会进入「快捷方式盒子」；右键快捷方式可在「软件分类」里手动指定类别。",
        );
        let has_files = cfg.boxes.iter().any(|b| b.kind == BoxKind::Files);
        let has_dirs = cfg.boxes.iter().any(|b| b.kind == BoxKind::Dirs);
        if !has_files || !has_dirs {
            hint(ui, pal, "缺少分类盒子：可用上方「新建分类盒子」补建。");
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
                    ui.label(crate::i18n::tr(model::CATEGORY_LABELS[i]));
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
            let kind_label = crate::i18n::tr(match kind {
                BoxKind::Files => "文件盒",
                BoxKind::Dirs => "目录盒",
                BoxKind::Shortcuts => "快捷方式盒",
                BoxKind::Clipboard => "剪贴板盒",
                BoxKind::Todo => "待办盒",
                BoxKind::Normal => "普通盒",
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(crate::i18n::trf("{}（{}）", &[&name, &kind_label]));
                if ui.button(crate::i18n::tr("重新打开")).clicked() {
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
            value_label(ui, pal, crate::i18n::trf("{} 字符", &[&max_chars]));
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
    group(ui, pal, "清理", true, |ui| {
        hint(
            ui,
            pal,
            "唤出热键与搜索、置顶、删除、暂停等操作见「快捷键」分类。",
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button(crate::i18n::tr("清空历史")).clicked() {
                actions.push(UiAction::ClearClipboard);
            }
            hint(ui, pal, "清空全部历史（含置顶项），不可恢复。");
        });
    });
}

fn pet(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette, actions: &mut Vec<UiAction>) {
    group(ui, pal, "桌面宠物", true, |ui| {
        check(ui, pal, "启用桌面宠物", &mut cfg.pet.enabled, true);
        let on = cfg.pet.enabled;
        row(ui, pal, "宠物图片", |ui| {
            let name = std::path::Path::new(&cfg.pet.image)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| crate::i18n::tr("未选择").to_string());
            value_label(ui, pal, name);
            if ui.button(crate::i18n::tr("选择…")).clicked() {
                actions.push(UiAction::PetPickImage);
            }
            if !cfg.pet.image.is_empty() && ui.button(crate::i18n::tr("清除")).clicked() {
                actions.push(UiAction::PetClearImage);
            }
        });
        hint(
            ui,
            pal,
            "支持 PNG/JPG。有透明通道直接使用；没有透明通道时按四角纯色自动抠背景。",
        );
        if on && cfg.pet.image.trim().is_empty() {
            hint(ui, pal, "尚未选择图片，宠物不会显示。");
        }
        row(ui, pal, "动效来源", |ui| {
            egui::ComboBox::from_id_salt("pet_anim")
                .selected_text(cfg.pet.anim.label())
                .show_ui(ui, |ui| {
                    for mode in PetAnimMode::ALL {
                        ui.selectable_value(&mut cfg.pet.anim, mode, mode.label());
                    }
                });
        });
        if cfg.pet.anim != PetAnimMode::Single {
            row(ui, pal, "序列帧目录", |ui| {
                let mut text = cfg.pet.frames_dir.clone();
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut text)
                            .desired_width(240.0)
                            .hint_text("含 PNG/JPG 的文件夹；react 子目录为点击反馈"),
                    )
                    .changed()
                {
                    cfg.pet.frames_dir = text;
                }
            });
        }
        if cfg.pet.anim != PetAnimMode::Frames {
            row(ui, pal, "Sprite Sheet", |ui| {
                let mut text = cfg.pet.sheet.clone();
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut text)
                            .desired_width(240.0)
                            .hint_text("整张 sheet 图片路径"),
                    )
                    .changed()
                {
                    cfg.pet.sheet = text;
                }
            });
            row(ui, pal, "单帧尺寸", |ui| {
                let mut fw = cfg.pet.frame_w;
                let mut fh = cfg.pet.frame_h;
                let w_changed = ui
                    .add(
                        egui::DragValue::new(&mut fw)
                            .range(0..=2048)
                            .suffix(crate::i18n::tr(" 宽")),
                    )
                    .changed();
                let h_changed = ui
                    .add(
                        egui::DragValue::new(&mut fh)
                            .range(0..=2048)
                            .suffix(crate::i18n::tr(" 高")),
                    )
                    .changed();
                if w_changed || h_changed {
                    cfg.pet.frame_w = fw;
                    cfg.pet.frame_h = fh;
                }
            });
        }
        if cfg.pet.anim != PetAnimMode::Single {
            row(ui, pal, "帧率", |ui| {
                let mut fps = cfg.pet.fps.clamp(1, 30);
                theme::slider_u32(ui, "pet_fps", pal, &mut fps, 1..=30, on);
                cfg.pet.fps = fps;
                value_label(ui, pal, format!("{fps} fps"));
            });
        }
        hint(
            ui,
            pal,
            "自动：序列帧目录 > sprite sheet > 单图。序列帧按文件名自然排序循环播放；\
             点击时若存在 react 子目录，会播放一次反馈动作。单帧尺寸填 0 表示自动。",
        );
        check(ui, pal, "自动去除纯色背景", &mut cfg.pet.remove_bg, on);
        row(ui, pal, "背景容差", |ui| {
            let mut tol = cfg.pet.bg_tolerance as u32;
            theme::slider_u32(
                ui,
                "pet_bg_tol",
                pal,
                &mut tol,
                0..=80,
                on && cfg.pet.remove_bg,
            );
            cfg.pet.bg_tolerance = tol as u8;
            value_label(ui, pal, tol.to_string());
        });
        hint(
            ui,
            pal,
            "容差越大，越接近背景色的边缘也会被抠掉；过高可能咬掉主体。",
        );
        check(ui, pal, "眨眼动画", &mut cfg.pet.blink, on);
        check(
            ui,
            pal,
            "自动定位眼睛（未手动框选时）",
            &mut cfg.pet.blink_auto,
            on,
        );
        hint(
            ui,
            pal,
            "眨眼只改眼睛区域：上眼睑从上方盖下、下眼睑轻微上抬，身体和其余像素完全不动。\
             自动定位在图片上半部找成对暗色区域；找不到时可以手动框选。",
        );
        if on && !cfg.pet.image.trim().is_empty() {
            eye_picker(ui, cfg, pal);
        }
        row(ui, pal, "显示高度", |ui| {
            let mut height = cfg.pet.height_pt.round().clamp(48.0, 320.0) as u32;
            theme::slider_u32(ui, "pet_height", pal, &mut height, 48..=320, on);
            cfg.pet.height_pt = height as f32;
            value_label(ui, pal, format!("{height} pt"));
        });
        row(ui, pal, "点击提示语", |ui| {
            let mut text = cfg.pet.click_lines.join("\n");
            if ui
                .add(
                    egui::TextEdit::multiline(&mut text)
                        .desired_rows(3)
                        .desired_width(260.0)
                        .hint_text("每行一条"),
                )
                .changed()
            {
                cfg.pet.click_lines = text
                    .lines()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
        });
        hint(
            ui,
            pal,
            "点击宠物时随机显示一条，不连续重复；留空则点击不弹提示。",
        );
        check(ui, pal, "久坐打瞌睡", &mut cfg.pet.sleep, on);
        check(ui, pal, "空闲时漫游", &mut cfg.pet.wander, on);
        hint(
            ui,
            pal,
            "三分钟没有点击或拖动后闭眼打瞌睡，点一下唤醒；漫游会在工作区内缓慢移动，\
             拖动或弹出提示时自动暂停。",
        );
        row(ui, pal, "动作脚本", |ui| {
            let mut text = cfg.pet.actions.clone();
            if ui
                .add(
                    egui::TextEdit::singleline(&mut text)
                        .desired_width(240.0)
                        .hint_text("TOML 路径；留空只用内置点击反馈"),
                )
                .changed()
            {
                cfg.pet.actions = text;
            }
        });
        hint(
            ui,
            pal,
            "动作脚本按关键帧描述缩放/倾斜/位移，点击时随机播放一个；文件格式示例：\
             [[actions]] name=\"点头\"，随后 [[actions.keyframes]] t/angle/dx/dy 各帧。",
        );
        check(ui, pal, "到期时由宠物提醒", &mut cfg.pet.notify_due, on);
        hint(
            ui,
            pal,
            "宠物可用时到期提醒完全由宠物气泡承接；宠物关闭、图片加载失败或窗口创建失败时才回退托盘气泡。\
             全屏/演示/锁屏期间排队，恢复后合并提示一次。",
        );
        row(ui, pal, "位置", |ui| {
            if ui.button(crate::i18n::tr("回到默认位置")).clicked() {
                actions.push(UiAction::PetResetPosition);
            }
            value_label(ui, pal, "拖动宠物即可移动，位置自动记住");
        });
        hint(
            ui,
            pal,
            "右键宠物：安静 1 小时 / 查看待办 / 隐藏宠物 / 打开设置。",
        );
    });
}

/// 设置页眼睛框选缓存：处理后的预览图 + 自动定位结果。
#[derive(Clone, Default)]
struct EyePreviewCache {
    sig: String,
    tex: Option<egui::TextureHandle>,
    auto: Option<crate::app::pet::EyeRects>,
    aspect: f32,
    err: Option<String>,
}

/// 眼睛区域预览：拖拽框选，手动框选优先于自动定位。
fn eye_picker(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette) {
    let path = std::path::PathBuf::from(cfg.pet.image.trim());
    let sig = crate::app::pet::pixel_signature(&path, &cfg.pet);
    let cache_id = egui::Id::unique("pet_eye_preview");
    let drag_id = egui::Id::unique("pet_eye_drag");
    let drag_id2 = egui::Id::unique("pet_eye_drag_current");
    let drag_side_id = egui::Id::unique("pet_eye_drag_side");
    let stale = ui
        .ctx()
        .data(|d| d.get_temp::<EyePreviewCache>(cache_id))
        .is_none_or(|c| c.sig != sig);
    if stale {
        let mut cache = EyePreviewCache {
            sig,
            ..Default::default()
        };
        match crate::app::pet::settings_preview(&path, &cfg.pet) {
            Ok((img, auto)) => {
                let (w, h) = img.dimensions();
                cache.aspect = (w as f32 / h.max(1) as f32).max(0.05);
                let color = egui::ColorImage::from_rgba_unmultiplied(
                    [w as usize, h as usize],
                    img.as_raw(),
                );
                cache.tex = Some(ui.ctx().load_texture(
                    "pet-eye-preview",
                    color,
                    egui::TextureOptions::LINEAR,
                ));
                cache.auto = auto;
            }
            Err(e) => cache.err = Some(e),
        }
        ui.ctx().data_mut(|d| d.insert_temp(cache_id, cache));
    }
    let cache = ui
        .ctx()
        .data(|d| d.get_temp::<EyePreviewCache>(cache_id))
        .unwrap_or_default();

    let mut manual: Vec<[f32; 4]> = cfg
        .pet
        .eye_rects
        .iter()
        .copied()
        .filter(|r| crate::app::pet::valid_eye_rect(*r))
        .take(2)
        .collect();
    manual.sort_by(|a, b| a[0].total_cmp(&b[0]));
    // 兼容旧配置：只有没有分别框选时才显示整体框。
    let legacy = cfg
        .pet
        .eye_rect
        .filter(|r| crate::app::pet::valid_eye_rect(*r))
        .filter(|_| manual.is_empty());
    row(ui, pal, "眼睛区域", |ui| {
        let label = crate::i18n::tr(if manual.len() >= 2 {
            "手动框选（左+右）"
        } else if manual.len() == 1 {
            "手动框选（1 只）"
        } else if legacy.is_some() {
            "旧整体框"
        } else if cache.auto.is_some() {
            "自动定位"
        } else {
            "未定位"
        })
        .to_string();
        value_label(ui, pal, label);
        if !(manual.is_empty() && legacy.is_none())
            && ui.button(crate::i18n::tr("恢复自动定位")).clicked()
        {
            cfg.pet.eye_rects.clear();
            cfg.pet.eye_rect = None;
        }
        for (i, r) in manual.iter().enumerate() {
            let name = crate::i18n::tr(if i == 0 { "左" } else { "右" });
            value_label(
                ui,
                pal,
                crate::i18n::trf(
                    "{}: {}%, {}%",
                    &[
                        &name,
                        &format!("{:.0}", r[0] * 100.0),
                        &format!("{:.0}", r[1] * 100.0),
                    ],
                ),
            );
        }
        if let Some(r) = legacy {
            value_label(
                ui,
                pal,
                crate::i18n::trf(
                    "{}%, {}%",
                    &[
                        &format!("{:.0}", r[0] * 100.0),
                        &format!("{:.0}", r[1] * 100.0),
                    ],
                ),
            );
        }
    });
    if let Some(err) = &cache.err {
        hint(ui, pal, &crate::i18n::trf("预览加载失败：{}", &[err]));
        return;
    }
    let Some(tex) = &cache.tex else {
        return;
    };
    // 预览限制高度，竖图不会把后面的设置项挤出窗口。
    let max_w = ui.available_width().clamp(120.0, 300.0);
    let max_h = 200.0;
    let width = (max_h * cache.aspect).min(max_w);
    let size = egui::vec2(width, width / cache.aspect);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
    ui.painter().image(
        tex.id(),
        rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
    let to_screen = |r: [f32; 4]| {
        egui::Rect::from_min_max(
            rect.min + egui::vec2(r[0] * rect.width(), r[1] * rect.height()),
            rect.min + egui::vec2((r[0] + r[2]) * rect.width(), (r[1] + r[3]) * rect.height()),
        )
    };
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    if resp.drag_started() {
        if let Some(p) = resp.interact_pointer_pos() {
            ui.ctx().data_mut(|d| d.insert_temp(drag_id, p));
            // 从左半边起笔框左眼，右半边起笔框右眼；每帧可分别覆盖。
            let side = usize::from(p.x >= rect.center().x);
            ui.ctx().data_mut(|d| d.insert_temp(drag_side_id, side));
        }
    }
    if resp.dragged() {
        if let Some(p) = resp.interact_pointer_pos() {
            ui.ctx().data_mut(|d| d.insert_temp(drag_id2, p));
        }
    }
    let start = ui.ctx().data(|d| d.get_temp::<egui::Pos2>(drag_id));
    let current = ui.ctx().data(|d| d.get_temp::<egui::Pos2>(drag_id2));
    let mut live: Option<egui::Rect> = None;
    if resp.dragged() {
        if let (Some(a), Some(p)) = (start, current) {
            live = Some(egui::Rect::from_two_pos(a, p));
        }
    }
    if resp.drag_stopped() {
        let end = current.or_else(|| resp.interact_pointer_pos());
        let side = ui
            .ctx()
            .data(|d| d.get_temp::<usize>(drag_side_id))
            .unwrap_or(0)
            .min(1);
        if let (Some(a), Some(p)) = (start, end) {
            let norm = |q: egui::Pos2| {
                egui::pos2(
                    ((q.x - rect.left()) / rect.width()).clamp(0.0, 1.0),
                    ((q.y - rect.top()) / rect.height()).clamp(0.0, 1.0),
                )
            };
            let (a, b) = (norm(a), norm(p));
            let (x0, x1) = (a.x.min(b.x), a.x.max(b.x));
            let (y0, y1) = (a.y.min(b.y), a.y.max(b.y));
            if x1 - x0 >= 0.01 && y1 - y0 >= 0.01 {
                // 保留另一只眼已有的框，只替换本次起笔的那一只。
                // 已有单框时按中心落在左右半边归档，避免先框右眼再框左眼时把右眼顶掉。
                let mut slots: [Option<[f32; 4]>; 2] = [None, None];
                for r in &manual {
                    let idx = usize::from(r[0] + r[2] * 0.5 >= 0.5);
                    let free = if slots[idx].is_none() { idx } else { 1 - idx };
                    if slots[free].is_none() {
                        slots[free] = Some(*r);
                    }
                }
                slots[side] = Some([x0, y0, x1 - x0, y1 - y0]);
                cfg.pet.eye_rects = slots.into_iter().flatten().collect();
                // 新框选覆盖旧的整体框，避免两套手动结果并存。
                cfg.pet.eye_rect = None;
            }
        }
        ui.ctx().data_mut(|d| d.remove_temp::<egui::Pos2>(drag_id));
        ui.ctx().data_mut(|d| d.remove_temp::<egui::Pos2>(drag_id2));
        ui.ctx().data_mut(|d| d.remove_temp::<usize>(drag_side_id));
    }
    // 已生效的区域：手动用强调色（左右眼各一框），自动用浅色；拖拽过程中画实时框。
    for r in &manual {
        ui.painter().rect_stroke(
            to_screen(*r),
            egui::CornerRadius::same(3),
            egui::Stroke::new(1.8, pal.accent),
            egui::StrokeKind::Inside,
        );
    }
    if let Some(r) = legacy {
        ui.painter().rect_stroke(
            to_screen(r),
            egui::CornerRadius::same(3),
            egui::Stroke::new(1.8, pal.accent),
            egui::StrokeKind::Inside,
        );
    }
    if manual.is_empty() && legacy.is_none() {
        if let Some(rects) = &cache.auto {
            for r in rects {
                ui.painter().rect_stroke(
                    to_screen(*r),
                    egui::CornerRadius::same(3),
                    egui::Stroke::new(1.5, egui::Color32::from_white_alpha(150)),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }
    if let Some(r) = live {
        ui.painter().rect_stroke(
            r,
            egui::CornerRadius::same(3),
            egui::Stroke::new(2.0, pal.accent),
            egui::StrokeKind::Inside,
        );
    }
    hint(
        ui,
        pal,
        "在图片左半边拖拽框左眼、右半边拖拽框右眼（可只框一只）；手动优先于自动定位。\
         旧的整体眼睛框仍会按中点自动拆成左右眼。点「恢复自动定位」清空手动结果；\
         自动定位失败且没有手动框选时不会眨眼。",
    );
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
            "自动：到期时弹托盘气泡，多项同时到期合并成一条；总是：同样弹托盘气泡（调试用）；不弹气泡：只保留盒内到期标识。",
        );
        row(ui, pal, "每日提醒时刻", |ui| {
            let mut hour = (cfg.reminder.daily_minute / 60).min(23);
            let mut minute = (cfg.reminder.daily_minute % 60).min(59);
            let hour_changed = ui
                .add(
                    egui::DragValue::new(&mut hour)
                        .range(0..=23)
                        .suffix(crate::i18n::tr(" 时")),
                )
                .changed();
            let minute_changed = ui
                .add(
                    egui::DragValue::new(&mut minute)
                        .range(0..=59)
                        .suffix(crate::i18n::tr(" 分")),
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
                    .suffix(crate::i18n::tr(" 分钟")),
            );
        });
        row(ui, pal, "稍后提醒", |ui| {
            ui.add(
                egui::DragValue::new(&mut cfg.reminder.snooze_min)
                    .range(1..=240)
                    .suffix(crate::i18n::tr(" 分钟")),
            );
        });
        hint(
            ui,
            pal,
            "只设日期的待办在「每日提醒时刻」提醒；「提前提醒」是新建到期时间的默认提前量。",
        );
    });
}

fn general(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette) {
    group(ui, pal, "语言", true, |ui| {
        row(ui, pal, "界面语言", |ui| {
            egui::ComboBox::from_id_salt("language_mode")
                .selected_text(cfg.general.language.label())
                .show_ui(ui, |ui| {
                    for mode in LanguageMode::ALL {
                        ui.selectable_value(&mut cfg.general.language, mode, mode.label());
                    }
                });
        });
        hint(
            ui,
            pal,
            "选择「跟随系统」时按 Windows 显示语言自动匹配；切换后立即生效。",
        );
    });
    group(ui, pal, "启动", true, |ui| {
        check(ui, pal, "开机自动启动", &mut cfg.general.autostart, true);
        check(
            ui,
            pal,
            "显示桌面整理层",
            &mut cfg.general.show_overlay,
            true,
        );
        check(
            ui,
            pal,
            "退出时自动还原桌面",
            &mut cfg.general.auto_rollback,
            true,
        );
        hint(
            ui,
            pal,
            "启动时记录桌面图标与顺序；正常退出时把盒子成员搬回原位并恢复顺序，运行期间新增的文件排在原有图标之后。崩溃后下次启动会先补还原。",
        );
        check(ui, pal, "输出调试日志", &mut cfg.general.log_debug, true);
        row(ui, pal, "启动延迟", |ui| {
            ui.add(
                egui::DragValue::new(&mut cfg.general.startup_delay_secs)
                    .range(0..=60)
                    .suffix(crate::i18n::tr(" 秒")),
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
            &crate::i18n::trf("配置文件：{}", &[&crate::util::config_path().display()]),
        );
        hint(
            ui,
            pal,
            &crate::i18n::trf("数据目录：{}", &[&crate::util::data_dir().display()]),
        );
        hint(
            ui,
            pal,
            &crate::i18n::trf("日志目录：{}", &[&crate::util::log_dir().display()]),
        );
    });
}

fn launcher(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette) {
    group(ui, pal, "启动台", true, |ui| {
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
                &crate::i18n::trf("已手动隐藏 {} 项：", &[&cfg.general.launcher_hidden.len()]),
            );
            let mut restore: Option<usize> = None;
            for (i, path) in cfg.general.launcher_hidden.iter().enumerate() {
                let name = std::path::Path::new(path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.clone());
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(name).size(12.0));
                    if ui.small_button(crate::i18n::tr("恢复")).clicked() {
                        restore = Some(i);
                    }
                });
            }
            if let Some(i) = restore {
                cfg.general.launcher_hidden.remove(i);
            }
            if ui.small_button(crate::i18n::tr("全部恢复")).clicked() {
                cfg.general.launcher_hidden.clear();
            }
        }
        hint(
            ui,
            pal,
            "启动台铺满工作区、不遮挡任务栏；唤出热键在「快捷键」分类中设置，也可通过托盘菜单打开。",
        );
    });
}

fn screenshot(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette) {
    group(ui, pal, "截图与贴图", true, |ui| {
        check(ui, pal, "启用截图与贴图", &mut cfg.screenshot.enabled, true);
        let on = cfg.screenshot.enabled;
        row(ui, pal, "保存目录", |ui| {
            ui.add_enabled(
                on,
                egui::TextEdit::singleline(&mut cfg.screenshot.save_dir)
                    .desired_width(300.0)
                    .hint_text(crate::i18n::tr("留空 = 图片\\Screenshots")),
            );
        });
        hint(
            ui,
            pal,
            "留空时保存到系统「图片\\Screenshots」；截图热键与恢复历史贴图热键在「快捷键」分类中设置。",
        );
    });
    group(ui, pal, "怎么用", false, |ui| {
        hint(
            ui,
            pal,
            "框选区域后可用工具条添加矩形、箭头、画笔、文字、序号与马赛克，再复制、保存、贴图或识别文字。",
        );
        hint(
            ui,
            pal,
            "贴图窗口：空格重新编辑，T 置顶，L 锁定位置，O 识别文字，Ctrl+C 复制，Ctrl+S 保存，Esc 或双击关闭。",
        );
        hint(ui, pal, "恢复历史贴图会把上次关闭的贴图重新放回桌面。");
    });
}

fn hotkeys(ui: &mut egui::Ui, cfg: &mut AppConfig, pal: &Palette) {
    group(ui, pal, "全局热键", true, |ui| {
        let others = other_hotkeys(cfg, HotkeyRole::Clipboard);
        hotkey_row(
            ui,
            pal,
            "剪贴板盒",
            "clip_hotkey",
            &mut cfg.clipboard.hotkey,
            &others,
            HotkeyRole::Clipboard,
        );
        let others = other_hotkeys(cfg, HotkeyRole::Launcher);
        hotkey_row(
            ui,
            pal,
            "启动台",
            "launcher_hotkey",
            &mut cfg.general.launcher_hotkey,
            &others,
            HotkeyRole::Launcher,
        );
        let others = other_hotkeys(cfg, HotkeyRole::Screenshot);
        hotkey_row(
            ui,
            pal,
            "截图",
            "shot_hotkey",
            &mut cfg.screenshot.hotkey,
            &others,
            HotkeyRole::Screenshot,
        );
        let others = other_hotkeys(cfg, HotkeyRole::RestorePins);
        hotkey_row(
            ui,
            pal,
            "恢复历史贴图",
            "restore_hotkey",
            &mut cfg.screenshot.restore_hotkey,
            &others,
            HotkeyRole::RestorePins,
        );
        hint(
            ui,
            pal,
            "点击快捷键框会清空原绑定，直接按下新组合键后按 Enter 保存，Esc 取消；组合冲突或被其它程序占用时会提示。",
        );
        hint(
            ui,
            pal,
            "截图/恢复贴图留空表示不注册该热键，仍可通过托盘菜单使用。",
        );
        if !cfg.screenshot.enabled {
            hint(ui, pal, "截图功能已关闭：截图与恢复贴图热键暂不注册。");
        }
    });
    group(ui, pal, "全部快捷键", true, |ui| {
        let shot_on = cfg.screenshot.enabled;
        let shot_missing = cfg.screenshot.hotkey.trim().is_empty();
        let restore_missing = cfg.screenshot.restore_hotkey.trim().is_empty();
        let shot_key = if shot_on && !shot_missing {
            cfg.screenshot.hotkey.clone()
        } else {
            crate::i18n::tr("未设置").to_string()
        };
        let restore_key = if shot_on && !restore_missing {
            cfg.screenshot.restore_hotkey.clone()
        } else {
            crate::i18n::tr("未设置").to_string()
        };
        let shot_desc = if !shot_on {
            "开始截图（截图功能已关闭）"
        } else if shot_missing {
            "开始截图（未设置热键，可用托盘菜单）"
        } else {
            "开始截图：框选、标注后复制/保存/贴图/识别文字"
        };
        let restore_desc = if !shot_on {
            "恢复历史贴图（截图功能已关闭）"
        } else if restore_missing {
            "恢复历史贴图（未设置热键，可用托盘菜单）"
        } else {
            "恢复上次关闭的历史贴图"
        };
        let global = [
            (
                cfg.clipboard.hotkey.clone(),
                "唤出/恢复剪贴板盒（关闭状态会自动重开）",
            ),
            (cfg.general.launcher_hotkey.clone(), "打开/关闭全屏启动台"),
            (shot_key, shot_desc),
            (restore_key, restore_desc),
        ];
        shortcut_section(ui, pal, "全局热键", "global", &global);
        shortcut_section(
            ui,
            pal,
            "桌面整理",
            "desktop",
            &[
                ("Ctrl+滚轮".to_string(), "调整桌面图标大小"),
                ("空格".to_string(), "快速预览选中的文件"),
                ("方向键".to_string(), "在盒子内移动选中项（Shift 扩展选区）"),
                ("Ctrl+A".to_string(), "全选（盒子条目或桌面图标）"),
                ("Ctrl+C".to_string(), "复制选中的图标名称"),
                ("Ctrl+Z".to_string(), "撤销粘贴到桌面的文件移动"),
                ("Esc".to_string(), "关闭快速预览 / 取消多选"),
                ("双击图标".to_string(), "打开文件或文件夹"),
                (
                    "右键图标".to_string(),
                    "打开、剪切、复制、删除、属性、移出盒子",
                ),
                (
                    "右键盒子".to_string(),
                    "重命名、配色、折叠、锁定、排序、删除",
                ),
                ("双击盒子标题".to_string(), "重命名盒子"),
            ],
        );
        shortcut_section(
            ui,
            pal,
            "启动台",
            "launcher",
            &[
                ("↑ ↓ ← →".to_string(), "移动选中项"),
                ("PgUp / PgDn / 滚轮".to_string(), "翻页"),
                ("Enter".to_string(), "打开选中项"),
                ("Esc".to_string(), "关闭启动台"),
                ("直接输入".to_string(), "按应用名 / 文件名过滤"),
            ],
        );
        shortcut_section(
            ui,
            pal,
            "剪贴板盒",
            "clipboard",
            &[
                ("左键".to_string(), "复制该条记录回剪贴板"),
                ("双击".to_string(), "粘贴该条记录到前台窗口"),
                ("顶 / 删".to_string(), "置顶或删除单条记录"),
                ("输入".to_string(), "搜索记录"),
            ],
        );
        shortcut_section(
            ui,
            pal,
            "截图与贴图",
            "screenshot",
            &[
                ("Esc / 右键".to_string(), "取消截图"),
                ("Delete / Backspace".to_string(), "删除选中的标注"),
                ("Enter".to_string(), "确认正在输入的文字标注"),
                ("空格".to_string(), "在贴图窗口重新编辑"),
                ("T / L".to_string(), "贴图窗口：置顶 / 锁定位置"),
                ("滚轮".to_string(), "贴图窗口：缩放大小"),
                ("O".to_string(), "贴图窗口：识别文字"),
                ("Ctrl+C / Ctrl+S".to_string(), "贴图窗口：复制 / 保存"),
                ("Esc / 双击".to_string(), "关闭贴图"),
            ],
        );
        shortcut_section(
            ui,
            pal,
            "托盘与其它",
            "tray",
            &[
                ("托盘左键".to_string(), "显示剪贴板盒"),
                (
                    "托盘右键".to_string(),
                    "显示/隐藏整理层、暂停记录、截图、设置、新建盒子、退出",
                ),
            ],
        );
    });
}

/// 快捷键速查表的一节：小标题 + 两列「键位 / 说明」。
fn shortcut_section(
    ui: &mut egui::Ui,
    pal: &Palette,
    title: &str,
    id: &str,
    rows: &[(String, &str)],
) {
    ui.add_space(theme::SPACE * 0.5);
    ui.label(
        RichText::new(crate::i18n::tr(title))
            .size(12.5)
            .strong()
            .color(pal.text),
    );
    ui.add_space(4.0);
    egui::Grid::new(("shortcuts_table", id))
        .num_columns(2)
        .spacing([18.0, 8.0])
        .show(ui, |ui| {
            for (key, desc) in rows {
                ui.label(RichText::new(key.as_str()).strong().color(pal.text));
                ui.label(RichText::new(crate::i18n::tr(desc)).color(pal.text_dim));
                ui.end_row();
            }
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
        egui::CollapsingHeader::new(
            RichText::new(crate::i18n::tr(title))
                .size(13.5)
                .strong()
                .color(pal.text),
        )
        // 折叠状态用原文作为稳定 id，切换语言时不会重置展开状态。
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
            Vec2::new(112.0, 24.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.label(
                    RichText::new(crate::i18n::tr(label))
                        .size(12.5)
                        .color(pal.text),
                );
            },
        );
        add(ui);
    });
}

fn hint(ui: &mut egui::Ui, pal: &Palette, text: &str) {
    ui.label(
        RichText::new(crate::i18n::tr(text))
            .size(11.5)
            .color(pal.text_dim),
    );
}

/// 滑杆右侧的当前值：固定宽度、右对齐，保证同一列的数值竖直对齐。
fn value_label(ui: &mut egui::Ui, pal: &Palette, text: impl Into<String>) {
    ui.allocate_ui_with_layout(
        Vec2::new(56.0, 18.0),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.label(RichText::new(text.into()).size(11.5).color(pal.text_dim));
        },
    );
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
            egui::Label::new(
                RichText::new(crate::i18n::tr(label))
                    .size(12.5)
                    .color(text_color),
            )
            .sense(if enabled {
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

/// 可配置的全局热键。数组顺序即 `RegisterHotKey` 的注册顺序：
/// 组合重复时，后面的会注册失败。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HotkeyRole {
    Clipboard,
    Launcher,
    Screenshot,
    RestorePins,
}

impl HotkeyRole {
    const GLOBAL: [HotkeyRole; 4] = [
        HotkeyRole::Clipboard,
        HotkeyRole::Launcher,
        HotkeyRole::Screenshot,
        HotkeyRole::RestorePins,
    ];

    fn title(self) -> &'static str {
        crate::i18n::tr(match self {
            Self::Clipboard => "剪贴板盒",
            Self::Launcher => "启动台",
            Self::Screenshot => "截图",
            Self::RestorePins => "恢复历史贴图",
        })
    }

    /// 消息窗口里的注册槽位，用于读取真实注册结果。
    fn kind(self) -> crate::platform::message_window::HotkeyKind {
        use crate::platform::message_window::HotkeyKind;
        match self {
            Self::Clipboard => HotkeyKind::Clipboard,
            Self::Launcher => HotkeyKind::Launcher,
            Self::Screenshot => HotkeyKind::Screenshot,
            Self::RestorePins => HotkeyKind::RestorePins,
        }
    }

    fn value(self, cfg: &AppConfig) -> &str {
        match self {
            Self::Clipboard => &cfg.clipboard.hotkey,
            Self::Launcher => &cfg.general.launcher_hotkey,
            Self::Screenshot => &cfg.screenshot.hotkey,
            Self::RestorePins => &cfg.screenshot.restore_hotkey,
        }
    }

    /// 该热键当前是否参与注册（截图关闭时对应的两项都不占用组合）。
    fn active(self, cfg: &AppConfig) -> bool {
        match self {
            Self::Screenshot | Self::RestorePins => cfg.screenshot.enabled,
            Self::Clipboard | Self::Launcher => true,
        }
    }

    /// 允许留空表示「不注册」。
    fn allows_empty(self) -> bool {
        matches!(self, Self::Screenshot | Self::RestorePins)
    }
}

/// 列出「其它仍生效的热键」，用于组合重复检测。
fn other_hotkeys(cfg: &AppConfig, role: HotkeyRole) -> Vec<(HotkeyRole, String)> {
    HotkeyRole::GLOBAL
        .into_iter()
        .filter(|r| *r != role && r.active(cfg))
        .map(|r| (r, r.value(cfg).to_string()))
        .collect()
}

/// `parse_hotkey` 的解析结果：(ctrl, alt, shift, win, 键名)。
type ParsedHotkey = (bool, bool, bool, bool, String);

/// 多个热键组合重复时返回提示（用于设置页顶部横幅）。
fn hotkey_conflict_banner(cfg: &AppConfig) -> Option<String> {
    let active: Vec<(HotkeyRole, ParsedHotkey)> = HotkeyRole::GLOBAL
        .into_iter()
        .filter(|r| r.active(cfg))
        .filter_map(|r| crate::config::parse_hotkey(r.value(cfg)).map(|p| (r, p)))
        .collect();
    for i in 0..active.len() {
        for j in (i + 1)..active.len() {
            if active[i].1 == active[j].1 {
                return Some(crate::i18n::trf(
                    "热键冲突：「{}」与「{}」绑定了相同组合 {}，后注册的「{}」会失效；请在「快捷键」中改掉一个。",
                    &[
                        &active[i].0.title(),
                        &active[j].0.title(),
                        &active[i].0.value(cfg),
                        &active[j].0.title(),
                    ],
                ));
            }
        }
    }
    None
}

/// 校验热键并返回可读的冲突说明（`None` 表示可以保存）。
///
/// 所有全局热键都走 `RegisterHotKey`，同一组合只有先注册的成功；因此这里直接
/// 阻止保存重复组合，并说明与哪一项冲突、谁会失效。
fn hotkey_issue(role: HotkeyRole, value: &str, others: &[(HotkeyRole, String)]) -> Option<String> {
    if value.trim().is_empty() {
        return if role.allows_empty() {
            None
        } else {
            Some(crate::i18n::tr("格式无效：需包含一个字母/数字/F1-F24，例如 Ctrl+Shift+V").into())
        };
    }
    let Some(parsed) = crate::config::parse_hotkey(value) else {
        return Some(
            crate::i18n::tr("格式无效：需包含一个字母/数字/F1-F24，例如 Ctrl+Shift+V").into(),
        );
    };
    for (other_role, other_value) in others {
        if crate::config::parse_hotkey(other_value) == Some(parsed.clone()) {
            return Some(crate::i18n::trf(
                "与「{}」热键相同：同一组合只有先注册的生效，请改成不同组合",
                &[&other_role.title()],
            ));
        }
    }
    if !parsed.0 && !parsed.1 && !parsed.2 && !parsed.3 {
        return Some(
            crate::i18n::tr("必须包含至少一个修饰键（Ctrl/Alt/Shift/Win），否则会抢占全局按键")
                .into(),
        );
    }
    if parsed.3 && !parsed.0 && !parsed.1 && !parsed.2 && parsed.4 == "D" {
        return Some(
            crate::i18n::tr("与系统 Win+D（显示桌面）冲突，该组合由系统保留，无法注册").into(),
        );
    }
    if parsed.4 == "SPACE" && !parsed.0 && !parsed.1 {
        return Some(crate::i18n::tr("与空格预览钩子冲突：请加入 Ctrl 或 Alt 修饰键").into());
    }
    None
}

/// 录制行的全局 id：同一时间只允许一行处于录制状态。
fn capture_row_id() -> egui::Id {
    egui::Id::unique("deskneat_hotkey_capture_row")
}

/// 结束录制并清掉录制状态（提交 / 取消 / 离开页面 / 关闭设置都走这里）。
pub fn stop_hotkey_capture(ctx: &egui::Context) {
    crate::platform::key_hook::end_hotkey_capture();
    ctx.data_mut(|d| d.insert_temp(capture_row_id(), String::new()));
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("deskneat_hotkey_capture_draft"),
            String::new(),
        )
    });
}

/// 热键输入框：VS Code 风格——点击后清空原绑定，按下组合键即显示，Enter 保存，Esc 取消。
///
/// 录制由低级键盘钩子完成，因此可以捕获 Win 组合，并且不会顺带触发系统快捷键。
/// 校验规则不变：格式非法、与其他热键重复、与系统保留组合冲突时标红且不写入配置。
fn hotkey_row(
    ui: &mut egui::Ui,
    pal: &Palette,
    label: &str,
    draft_id: &'static str,
    value: &mut String,
    others: &[(HotkeyRole, String)],
    role: HotkeyRole,
) {
    let draft_key = egui::Id::unique("deskneat_hotkey_capture_draft");
    let active = ui
        .ctx()
        .data(|d| d.get_temp::<String>(capture_row_id()))
        .unwrap_or_default();
    let mut capturing = active == draft_id;
    let mut draft = if capturing {
        ui.ctx()
            .data(|d| d.get_temp::<String>(draft_key))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let mut stopped = false;

    if capturing {
        // 窗口失去焦点（切到别的程序）时结束录制，避免钩子继续吞掉全系统按键。
        if ui.input(|i| i.viewport().focused == Some(false)) {
            stopped = true;
        } else {
            // 钩子只在按键时写结果，不产生 egui 事件，因此录制期间主动刷新。
            ui.ctx().request_repaint();
            if let Some(combo) = crate::platform::key_hook::take_captured_combo() {
                draft = combo;
            }
            let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
            if esc {
                // 这一下 Esc 只取消录制，不再关闭设置窗口。
                HOTKEY_ESCAPE_CONSUMED.store(true, Ordering::Relaxed);
                stopped = true;
            } else if enter {
                let empty_ok = role.allows_empty() && draft.trim().is_empty();
                let valid = !draft.trim().is_empty() || empty_ok;
                if valid && hotkey_issue(role, &draft, others).is_none() {
                    *value = draft.clone();
                    stopped = true;
                    draft.clear();
                }
            } else if draft.is_empty() {
                // 钩子不可用时的兜底：仍从 egui 事件取组合键。
                if let Some(combo) = capture_hotkey(ui.ctx()) {
                    draft = combo;
                }
            }
        }
    }

    let field_text = if capturing && !stopped {
        if draft.is_empty() {
            crate::i18n::tr("请按下组合键…").to_string()
        } else {
            draft.clone()
        }
    } else if value.trim().is_empty() {
        crate::i18n::tr("未设置").to_string()
    } else {
        value.clone()
    };
    let field_color = if capturing && !stopped && draft.is_empty() {
        pal.text_dim
    } else {
        pal.text
    };
    let mut clicked_outside = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = theme::SPACE;
        ui.allocate_ui_with_layout(
            Vec2::new(112.0, 24.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.label(
                    RichText::new(crate::i18n::tr(label))
                        .size(12.5)
                        .color(pal.text),
                );
            },
        );
        let button = egui::Button::new(
            RichText::new(field_text)
                .size(12.5)
                .monospace()
                .color(field_color),
        )
        .fill(pal.card_bg)
        .stroke(egui::Stroke::new(
            1.0,
            if capturing { pal.accent } else { pal.border },
        ))
        .min_size(egui::vec2(220.0, 28.0));
        let resp = ui.add(button).on_hover_text(crate::i18n::tr(
            "点击后按下新的组合键；Enter 保存，Esc 取消",
        ));
        if resp.clicked() && !capturing {
            // 首次点击即清空原绑定，等待用户按下新组合。
            draft.clear();
            capturing = true;
            stopped = false;
            crate::platform::key_hook::begin_hotkey_capture();
            ui.ctx()
                .data_mut(|d| d.insert_temp(capture_row_id(), draft_id.to_string()));
            ui.ctx()
                .data_mut(|d| d.insert_temp(draft_key, String::new()));
        } else if capturing && !stopped && ui.input(|i| i.pointer.any_click()) && !resp.hovered() {
            // 点击别处 = 取消（若另一行刚开始录制，则交给那一行处理）。
            let active_now = ui
                .ctx()
                .data(|d| d.get_temp::<String>(capture_row_id()))
                .unwrap_or_default();
            if active_now == draft_id {
                clicked_outside = true;
            }
        }
        if capturing && hotkey_issue(role, &draft, others).is_some() && !draft.is_empty() {
            let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
            icons::paint(ui.painter(), icon_rect, Icon::Warning, theme::DANGER);
            ui.label(
                RichText::new(crate::i18n::tr("冲突"))
                    .size(11.5)
                    .strong()
                    .color(theme::DANGER),
            );
        }
    });
    if clicked_outside {
        stopped = true;
    }
    if stopped {
        stop_hotkey_capture(ui.ctx());
        capturing = false;
    }
    // 若另一行在本帧抢先开始录制，则不要把草稿写回共享槽位。
    let still_active = ui
        .ctx()
        .data(|d| d.get_temp::<String>(capture_row_id()))
        .unwrap_or_default()
        == draft_id;
    if capturing && still_active {
        ui.ctx()
            .data_mut(|d| d.insert_temp(draft_key, draft.clone()));
        hint(ui, pal, "按下组合键后按 Enter 保存；Esc 或点击别处取消。");
        if !draft.is_empty() {
            if let Some(msg) = hotkey_issue(role, &draft, others) {
                ui.label(RichText::new(msg).size(11.5).color(theme::DANGER));
            }
        }
    } else if !capturing {
        match hotkey_issue(role, value, others) {
            Some(msg) => {
                ui.label(RichText::new(msg).size(11.5).color(theme::DANGER));
            }
            None if value.trim().is_empty() => {
                hint(ui, pal, "留空 = 不注册该热键");
            }
            None => hotkey_registration_hint(ui, role, value),
        }
    }
}

/// 录制状态下从本帧输入事件里取一个组合键；没有可用按键时返回 `None` 继续等待。
///
/// 仅作为键盘钩子不可用时的兜底（钩子会吞掉按键，egui 收不到）。
/// Enter / Esc 留给录制流程做「保存 / 取消」。
fn capture_hotkey(ctx: &egui::Context) -> Option<String> {
    let events = ctx.input(|i| i.events.clone());
    for event in events {
        let egui::Event::Key {
            key,
            pressed: true,
            repeat: false,
            modifiers,
            ..
        } = event
        else {
            continue;
        };
        // Enter / Esc 是「保存 / 取消」，不作为录制结果。
        if matches!(key, egui::Key::Escape | egui::Key::Enter) {
            continue;
        }
        let Some(token) = key_token(key) else {
            continue;
        };
        return Some(format_binding(modifiers, token));
    }
    None
}

/// 把 egui 按键映射成配置可解析的键名；标点等不受支持的键返回 `None`。
fn key_token(key: egui::Key) -> Option<&'static str> {
    let name = key.name();
    let upper = name.to_ascii_uppercase();
    let supported = matches!(
        upper.as_str(),
        "ENTER"
            | "RETURN"
            | "TAB"
            | "ESC"
            | "ESCAPE"
            | "SPACE"
            | "UP"
            | "DOWN"
            | "LEFT"
            | "RIGHT"
            | "HOME"
            | "END"
            | "PAGEUP"
            | "PAGEDOWN"
            | "INSERT"
            | "DELETE"
            | "DEL"
    ) || (upper.len() == 1 && upper.chars().all(|c| c.is_ascii_alphanumeric()))
        || upper
            .strip_prefix('F')
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|n| (1..=24).contains(&n));
    supported.then_some(name)
}

/// 按固定顺序拼出配置字符串（Ctrl、Alt、Shift、键名）。
fn format_binding(modifiers: egui::Modifiers, key: &str) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(5);
    if modifiers.ctrl {
        parts.push("Ctrl");
    }
    if modifiers.alt {
        parts.push("Alt");
    }
    if modifiers.shift {
        parts.push("Shift");
    }
    parts.push(key);
    parts.join("+")
}

/// 显示全局热键的实际注册结果：成功后给出确认，被其它程序占用时给出说明。
///
/// 仅当配置里的组合与消息线程当前装载的组合一致时才提示，避免配置刚改动、
/// 尚未重新注册时把上一版的结果误报给用户。
fn hotkey_registration_hint(ui: &mut egui::Ui, role: HotkeyRole, value: &str) {
    use crate::platform::message_window::{active_hotkey, hotkey_state, HotkeySpec, HotkeyState};

    // Win+Space 被系统输入法切换占用，RegisterHotKey 必然失败；启动台改用键盘钩子接管。
    if role == HotkeyRole::Launcher
        && crate::config::parse_hotkey(value)
            == Some((false, false, false, true, "SPACE".to_string()))
    {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add_space(112.0);
            let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), egui::Sense::hover());
            icons::paint(
                ui.painter(),
                icon_rect,
                Icon::Check,
                crate::ui::tokens::SUCCESS,
            );
            ui.label(
                RichText::new(crate::i18n::tr(
                    "已生效：Win+Space 由键盘钩子接管（会同时占用系统的输入法切换）",
                ))
                .size(11.5)
                .color(crate::ui::tokens::SUCCESS),
            );
        });
        return;
    }

    let kind = role.kind();
    if active_hotkey(kind) != HotkeySpec::from_config(value) {
        // 消息线程尚未装载新组合：稍后补一帧刷新结果。
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(200));
        return;
    }
    let (icon, text, color) = match hotkey_state(kind) {
        HotkeyState::Registered => (
            Icon::Check,
            crate::i18n::tr("已生效：全局可按此组合触发").to_string(),
            crate::ui::tokens::SUCCESS,
        ),
        HotkeyState::Failed { code: 1409 } => (
            Icon::Warning,
            crate::i18n::tr("注册失败：该组合已被其他程序占用，请换一个组合").to_string(),
            theme::DANGER,
        ),
        HotkeyState::Failed { code } => (
            Icon::Warning,
            crate::i18n::trf("注册失败（系统错误码 {}），请换一个组合", &[&code]),
            theme::DANGER,
        ),
        HotkeyState::Unknown => return,
    };
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add_space(112.0);
        let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), egui::Sense::hover());
        icons::paint(ui.painter(), icon_rect, icon, color);
        ui.label(RichText::new(text).size(11.5).color(color));
    });
}

#[cfg(test)]
mod tests {
    use super::{hotkey_issue, HotkeyRole};

    #[test]
    fn captured_keys_map_to_config_names() {
        use egui::Key;
        assert_eq!(super::key_token(Key::V), Some("V"));
        assert_eq!(super::key_token(Key::Num5), Some("5"));
        assert_eq!(super::key_token(Key::F12), Some("F12"));
        assert_eq!(super::key_token(Key::PageUp), Some("PageUp"));
        assert_eq!(super::key_token(Key::Colon), None);
        assert_eq!(super::key_token(Key::F25), None);
    }

    /// 真实喂入一帧 egui 键盘事件，确认录制能取到组合键并格式化成配置写法。
    #[test]
    fn capture_reads_key_combo_from_input_events() {
        let ctx = egui::Context::default();
        ctx.begin_pass(egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::V,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
            }],
            ..Default::default()
        });
        let captured = super::capture_hotkey(&ctx);
        let mut output = ctx.end_pass();
        output.textures_delta.clear();
        assert_eq!(captured.as_deref(), Some("Ctrl+Shift+V"));
    }

    #[test]
    fn captured_binding_matches_config_format() {
        let modifiers = egui::Modifiers {
            ctrl: true,
            alt: true,
            ..Default::default()
        };
        let binding = super::format_binding(modifiers, "SPACE");
        assert_eq!(binding, "Ctrl+Alt+SPACE");
        let spec = crate::platform::message_window::HotkeySpec::from_config(&binding)
            .expect("录制的组合应能被配置解析");
        assert_eq!(spec.describe(), "Ctrl+Alt+SPACE");
        let shift = egui::Modifiers {
            shift: true,
            ..Default::default()
        };
        assert!(hotkey_issue(
            HotkeyRole::Launcher,
            &super::format_binding(shift, "F2"),
            &[]
        )
        .is_none());
    }

    fn others(pairs: &[(HotkeyRole, &str)]) -> Vec<(HotkeyRole, String)> {
        pairs.iter().map(|(r, v)| (*r, v.to_string())).collect()
    }

    #[test]
    fn identical_hotkeys_are_rejected_and_name_the_loser() {
        let msg = hotkey_issue(
            HotkeyRole::Launcher,
            "Ctrl+Shift+V",
            &others(&[(HotkeyRole::Clipboard, "ctrl+shift+v")]),
        )
        .unwrap();
        assert!(msg.contains("剪贴板"));
        assert!(hotkey_issue(
            HotkeyRole::Clipboard,
            "Ctrl+Shift+V",
            &others(&[(HotkeyRole::Launcher, "Ctrl+Shift+V")]),
        )
        .is_some());
    }

    #[test]
    fn launcher_hotkey_rejects_bare_and_reserved_combos() {
        assert!(hotkey_issue(HotkeyRole::Launcher, "Space", &[]).is_some());
        assert!(hotkey_issue(HotkeyRole::Launcher, "Win+D", &[]).is_some());
        assert!(hotkey_issue(HotkeyRole::Launcher, "Shift+Space", &[]).is_some());
        assert!(hotkey_issue(HotkeyRole::Launcher, "Ctrl+Alt+Space", &[]).is_none());
        assert!(hotkey_issue(HotkeyRole::Launcher, "Ctrl+Win+F1", &[]).is_none());
    }

    #[test]
    fn invalid_hotkey_is_reported() {
        assert!(hotkey_issue(HotkeyRole::Clipboard, "Ctrl+", &[]).is_some());
        assert!(hotkey_issue(HotkeyRole::Clipboard, "Ctrl+A+B", &[]).is_some());
        assert!(hotkey_issue(
            HotkeyRole::Clipboard,
            "Ctrl+Shift+V",
            &others(&[(HotkeyRole::Launcher, "Ctrl+Shift+C")]),
        )
        .is_none());
    }

    #[test]
    fn screenshot_hotkeys_allow_empty_and_detect_cross_conflicts() {
        // 截图/恢复贴图允许留空 = 不注册。
        assert!(hotkey_issue(HotkeyRole::Screenshot, "", &[]).is_none());
        assert!(hotkey_issue(HotkeyRole::RestorePins, "  ", &[]).is_none());
        // 与截图热键重复时必须报出对方名称。
        let msg = hotkey_issue(
            HotkeyRole::RestorePins,
            "Ctrl+Alt+A",
            &others(&[(HotkeyRole::Screenshot, "ctrl+alt+a")]),
        )
        .unwrap();
        assert!(msg.contains("截图"));
    }

    #[test]
    fn conflict_banner_covers_all_four_roles() {
        let mut cfg = crate::config::AppConfig::default();
        cfg.screenshot.restore_hotkey = cfg.clipboard.hotkey.clone();
        let banner = super::hotkey_conflict_banner(&cfg).expect("重复组合应产生横幅");
        assert!(banner.contains("剪贴板盒"));
        assert!(banner.contains("恢复历史贴图"));
        // 截图功能关闭时，截图相关热键不参与冲突判定。
        cfg.screenshot.enabled = false;
        assert!(super::hotkey_conflict_banner(&cfg).is_none());
    }

    /// 逐个分类渲染：确认新增的「启动台 / 截图与贴图」等页面不会 panic，
    /// 且仅浏览不会改写配置。
    #[test]
    fn every_settings_category_renders_headless() {
        let ctx = egui::Context::default();
        crate::ui::theme::apply(&ctx, true);
        let pal = crate::ui::theme::palette(true);
        for cat in super::Cat::ALL {
            let mut cfg = crate::config::AppConfig::default();
            let snapshot = cfg.clone();
            let mut actions = Vec::new();
            let mut held = false;
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                super::content(ui, cat, &mut cfg, &pal, &mut actions, &mut held);
            });
            output.textures_delta.clear();
            assert!(
                !output.shapes.is_empty(),
                "分类「{}」应产生绘制输出",
                cat.label()
            );
            assert_eq!(cfg, snapshot, "仅浏览分类「{}」不应改写配置", cat.label());
        }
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
