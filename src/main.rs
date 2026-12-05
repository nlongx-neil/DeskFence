#![cfg_attr(
    any(not(debug_assertions), feature = "no-console"),
    windows_subsystem = "windows"
)]

//! DeskNeat：纯 Rust Windows 桌面整理 + 剪贴板历史。

use deskneat::app::DeskApp;
use deskneat::config::AppConfig;
use deskneat::platform::{
    autostart, desktop,
    single_instance::{self, SingleInstance},
};
use deskneat::{logging, migration, startup, startup_gate, ui, util, watcher};
use eframe::egui;
use log::LevelFilter;

/// 迁移 CLI：`--migrate-boxes` 真实执行，`--migrate-boxes --dry-run` 只读报告。
///
/// 返回进程退出码：0 成功/仅 dry-run，2 已有实例在运行，3 存在失败条目。
fn run_migration_cli(dry_run: bool) -> i32 {
    let (guard, already_running) = SingleInstance::acquire();
    if already_running {
        let msg = "检测到 DeskNeat 正在运行。迁移涉及真实文件，拒绝并行执行；请先退出应用再重试。";
        log::error!("{msg}");
        println!("{msg}");
        let _ = std::fs::write(util::data_dir().join("migration-report.txt"), msg);
        drop(guard);
        return 2;
    }

    let path = util::config_path();
    let (mut cfg, warning) = AppConfig::load(&path);
    if let Some(w) = &warning {
        log::warn!("{w}");
    }
    let boxes_dir = util::boxes_dir();
    let desktop = util::user_desktop_dir();
    let seeded = migration::seed_legacy_members(&mut cfg, &boxes_dir);
    let plan = migration::plan(&boxes_dir, &desktop, &cfg.boxes);
    let before = watcher::scan_dir(&desktop).len();

    let mut text = migration::format_plan(&plan, &desktop);
    if seeded > 0 {
        text.push_str(&format!(
            "已从旧盒子目录接管 {seeded} 个成员引用（只读，不移动文件）\n"
        ));
    }
    text.push_str(&format!("桌面文件数量：迁移前 {before}\n"));

    let mut code = 0;
    if dry_run {
        text.push_str(&format!(
            "预计迁移后桌面文件数量：{}\n（dry-run 未改动任何文件）\n",
            before + plan.total_files()
        ));
    } else {
        let report = migration::apply(&plan, &mut cfg, &desktop);
        let after = watcher::scan_dir(&desktop).len();
        text.push_str(&migration::format_report(&report));
        text.push_str(&format!("桌面文件数量：迁移前 {before}，迁移后 {after}\n"));
        if let Err(e) = AppConfig::save_now(&path, &cfg) {
            text.push_str(&format!("保存配置失败：{e}\n"));
            code = 3;
        }
        if report.failed() > 0 {
            code = 3;
        }
    }

    println!("{text}");
    log::info!("{text}");
    let _ = std::fs::create_dir_all(util::data_dir());
    if let Err(e) = std::fs::write(util::data_dir().join("migration-report.txt"), &text) {
        log::error!("写入迁移报告失败: {e}");
    }
    drop(guard);
    code
}

/// 手工回滚 CLI：`--rollback-box-moves <manifest.json>`。
///
/// 返回进程退出码：0 成功，1 参数/读写错误，2 已有实例在运行，3 有回滚失败项。
fn run_rollback_cli(manifest: &std::path::Path) -> i32 {
    let (guard, already_running) = SingleInstance::acquire();
    if already_running {
        println!("检测到 DeskNeat 正在运行，请先退出应用再回滚。");
        drop(guard);
        return 2;
    }
    let path = util::config_path();
    let (mut cfg, warning) = AppConfig::load(&path);
    if let Some(w) = &warning {
        log::warn!("{w}");
    }
    let mut text = String::new();
    let mut code = 0;
    match deskneat::boxstore::rollback_manifest(&mut cfg, manifest) {
        Ok((restored, warnings)) => {
            text.push_str(&format!(
                "盒子迁移回滚完成：恢复 {restored} 项（清单 {}）\n",
                manifest.display()
            ));
            for w in &warnings {
                text.push_str(&format!("警告：{w}\n"));
            }
            if !warnings.is_empty() {
                code = 3;
            }
            if let Err(e) = AppConfig::save_now(&path, &cfg) {
                text.push_str(&format!("保存配置失败：{e}\n"));
                code = 3;
            }
        }
        Err(e) => {
            text.push_str(&format!("回滚失败：{e}\n"));
            code = 1;
        }
    }
    println!("{text}");
    log::info!("{text}");
    let _ = std::fs::create_dir_all(util::data_dir());
    let _ = std::fs::write(util::data_dir().join("box-move-rollback.txt"), &text);
    drop(guard);
    code
}

/// 程序化矢量渲染的窗口图标（与托盘、exe 资源同源，不读取位图文件）。
fn window_icon() -> Option<egui::IconData> {
    let (width, height, rgba) = deskneat::brand::render(256);
    Some(egui::IconData {
        rgba,
        width,
        height,
    })
}

fn main() {
    // 进程起点：后续所有启动阶段都以这里为零点记录毫秒耗时。
    startup::mark_start();
    // 改名后首次启动：必须在 startup::init() 之前迁移，否则启动日志会先建出
    // 新的数据目录，导致迁移判定为「新目录已存在」而跳过。
    util::migrate_legacy_data_dir();
    // 最早一步：同步写启动日志（含 OS 版本/能力探测）。GUI 进程没有控制台，
    // 之后的任何失败都必须落到这个文件里，否则用户看到的就是「双击毫无反应」。
    startup::init();
    startup::step("logging::init");
    if let Err(e) = logging::init(&util::log_dir(), LevelFilter::Info) {
        startup::note(&format!("文件日志初始化失败（后续仅写 startup.log）: {e}"));
    }
    std::panic::set_hook(Box::new(|info| {
        startup::panic_report(&info.to_string());
        log::error!("未捕获的 panic: {info}");
    }));
    log::info!("DeskNeat 启动");
    if let Some((major, minor, build)) = startup::os_build() {
        log::info!("系统版本: Windows {major}.{minor} build {build}");
    }

    let code = run();
    // 日志由后台线程落盘，退出前同步一次，避免尾部日志丢失。
    log::logger().flush();
    std::process::exit(code);
}

/// 开机自启时先等桌面就绪，再额外延迟；返回「当前是否已就绪」。
///
/// 未由自启命令拉起时只做一次瞬时探测，不阻塞手动启动。
fn wait_for_desktop(cfg: &AppConfig, launched_by_autostart: bool) -> bool {
    let autostart_launch = cfg.general.autostart && launched_by_autostart;
    if !startup_gate::should_wait_for_desktop(autostart_launch) {
        let ready = desktop::desktop_ready();
        startup::note(&format!(
            "桌面就绪探测（手动启动，不等待）：{}",
            ready.summary()
        ));
        return ready.ready();
    }

    let mut waiter = startup_gate::DesktopWaiter::new(
        startup_gate::READY_REQUIRED_STREAK,
        startup_gate::READY_TIMEOUT,
    );
    loop {
        let state = desktop::desktop_ready();
        match waiter.observe(state.ready(), startup_gate::READY_POLL) {
            Some(startup_gate::WaitOutcome::Ready) => {
                startup::note(&format!(
                    "桌面已就绪：等待 {} ms（{}）",
                    waiter.elapsed().as_millis(),
                    state.summary()
                ));
                break;
            }
            Some(startup_gate::WaitOutcome::TimedOut) => {
                startup::note(&format!(
                    "等待桌面就绪超时（{} ms），继续启动；最后状态：{}",
                    waiter.elapsed().as_millis(),
                    state.summary()
                ));
                break;
            }
            None => std::thread::sleep(startup_gate::READY_POLL),
        }
    }

    let delay = startup_gate::extra_delay(autostart_launch, cfg.general.startup_delay_secs);
    if !delay.is_zero() {
        startup::note(&format!("桌面就绪后额外延迟 {} 秒", delay.as_secs()));
        std::thread::sleep(delay);
    }
    desktop::desktop_ready().ready()
}

/// 真正的主流程。返回进程退出码；任何致命错误都会先写启动日志并弹消息框。
fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // 退出后台任务：等待 Explorer 枚举完成后写回图标位置（不持有单实例锁）。
    if let Some(pos) = args.iter().position(|a| a == "--restore-desktop-positions") {
        let Some(session) = args.get(pos + 1) else {
            return 1;
        };
        let (_, fail) = deskneat::session::restore_positions_from_file(std::path::Path::new(session));
        return if fail == 0 { 0 } else { 3 };
    }
    if args.iter().any(|a| a == "--migrate-boxes") {
        let dry_run = args.iter().any(|a| a == "--dry-run");
        return run_migration_cli(dry_run);
    }
    if let Some(pos) = args.iter().position(|a| a == "--rollback-box-moves") {
        let Some(manifest) = args.get(pos + 1) else {
            println!("用法：DeskNeat.exe --rollback-box-moves <清单.json>");
            return 1;
        };
        return run_rollback_cli(std::path::Path::new(manifest));
    }

    startup::step("配置加载");
    // 先按系统语言初始化，配置里的默认文案（新盒子名称、宠物台词等）才会跟随系统；
    // 读取配置后再按显式设置覆盖。
    deskneat::i18n::set_lang(deskneat::i18n::Lang::detect_system());
    let (cfg, warning) = AppConfig::load(&util::config_path());
    // 语言需在字体安装与任何界面绘制之前生效。
    deskneat::i18n::set_lang(cfg.general.language.resolve());
    log::set_max_level(if startup::diag_enabled() || cfg.general.log_debug {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    });
    if let Some(w) = &warning {
        log::warn!("{w}");
    }

    startup::step("启动延迟：等待桌面就绪");
    // 只有「自启命令拉起的进程」才等待，手动双击即使开了自启也不额外延迟。
    // 旧版本写入的 Run 命令没有 --autostart 标记，这里顺手升级一次。
    if cfg.general.autostart {
        autostart::remove_legacy();
        if !autostart::command_has_startup_arg() {
            match autostart::set_enabled(true) {
                Ok(()) => startup::note("已升级开机自启命令（追加 --autostart 标记）"),
                Err(e) => log::warn!("升级开机自启命令失败: {e}"),
            }
        }
    }
    let launched_by_autostart = autostart::launched_by_autostart();

    startup::step("创建数据目录");
    if let Err(e) = std::fs::create_dir_all(util::data_dir()) {
        log::error!("创建数据目录失败: {e}");
        startup::note(&format!("创建数据目录失败: {e}"));
    }
    if let Err(e) = std::fs::create_dir_all(util::thumbs_dir()) {
        log::error!("创建缩略图目录失败: {e}");
    }

    startup::step("单实例互斥");
    let (guard, already_running) = SingleInstance::acquire();
    if already_running {
        // 必须"先确认单实例、再做任何桌面层恢复"：否则第二个进程可能在退出前
        // 把第一个实例正在接管的桌面图标层恢复出来，导致桌面图标闪现/错乱。
        log::info!("检测到已有实例，本进程仅负责唤醒后退出");
        let mut woke = false;
        for attempt in 0..15 {
            if SingleInstance::signal_existing() {
                woke = true;
                log::info!("已向运行中实例发送唤醒请求（第 {} 次尝试）", attempt + 1);
                break;
            }
            // 首个实例可能刚启动、消息窗口尚未创建，短暂重试避免"双击无反应"。
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if !woke {
            // 首个实例可能正在「等桌面就绪 + 启动延迟」而还没建消息窗口：
            // 此时静默退出即可（它稍后会自己出现），不要误报成卡死。
            if single_instance::startup_in_progress() {
                log::info!("已有实例正在启动（等待桌面就绪/延迟），本进程静默退出");
                drop(guard);
                return 0;
            }
            // 只有这里仍保持静默的话，用户会以为程序"死了"：弹框告知真实原因。
            log::error!("已检测到运行中实例，但唤醒失败（消息窗口未响应）");
            startup::fatal(
                deskneat::i18n::tr("单实例唤醒"),
                deskneat::i18n::tr(
                    "已检测到 DeskNeat 正在运行，但无法唤醒它（消息窗口无响应）。\n\
                     可能是旧实例卡死或隐藏消息窗口创建失败：请在任务管理器结束该进程后重试。",
                ),
            );
            drop(guard);
            return 1;
        }
        drop(guard);
        return 0;
    }

    // 持有单实例锁之后再等待：避免等待期间第二个进程把「还没建消息窗口」误判成卡死。
    let _startup_marker = single_instance::mark_starting();
    // 登录早期 Progman/DefView/任务栏还没建好，此时任何接管动作都可能把桌面洗成
    // 空白或把布局洗掉。等待有上限，超时照常启动。
    let desktop_ready = wait_for_desktop(&cfg, launched_by_autostart);

    startup::step("恢复上次异常退出的桌面图标层");
    // 上次崩溃/强杀后可能遗留隐藏的桌面图标层，仅在拿到单实例锁后恢复；
    // 桌面尚未就绪时不做（等 DeskApp 的就绪门控接管后再恢复，避免早期动桌面）。
    if desktop_ready {
        desktop::recover_stale_session();
    } else {
        startup::note("桌面尚未就绪：延后恢复上次隐藏的图标层");
    }

    // 叠加层按显示器工作区定位/定尺（排除任务栏），而不是整屏矩形。
    startup::step("计算叠加层工作区");
    let area = desktop::work_area();
    let scale = desktop::system_scale().max(1.0);
    let size = egui::vec2(area.w as f32 / scale, area.h as f32 / scale);
    let origin = egui::pos2(area.x as f32 / scale, area.y as f32 / scale);
    log::info!(
        "工作区: {}x{} @ ({}, {})，缩放 {scale:.2}",
        area.w,
        area.h,
        area.x,
        area.y
    );
    startup::note(&format!(
        "工作区: {}x{} @ ({}, {})，系统缩放 {scale:.2}",
        area.w, area.h, area.x, area.y
    ));

    startup::step("构建视口参数");
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(desktop::OVERLAY_TITLE)
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(false)
        .with_window_level(egui::WindowLevel::AlwaysOnBottom)
        // 创建后首帧会先把窗口放到桌面宿主之上；如果这里允许"激活显示"，
        // winit 会用 SW_SHOW 把刚排好的窗口重新提到普通层顶部，压住启动前
        // 已打开的应用窗口（直到前台/桌面事件触发一次校正）。叠加层本身是
        // NOACTIVATE 的，创建时就不该抢焦点。
        .with_active(false)
        .with_taskbar(false)
        .with_clamp_size_to_monitor_size(false)
        .with_inner_size(size)
        .with_position(origin);
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    } else {
        startup::note("exe 内嵌 ICO 解析失败，窗口图标缺失");
    }

    // 渲染只有一条后端：glow/WGL（硬件 OpenGL）。不再提供软件光栅化降级：
    // 需要在没有 OpenGL 3.3 的机器上运行时，请在有显卡驱动的环境中使用。
    startup::note("渲染后端: glow(OpenGL)");
    startup::step("渲染后端尝试: glow(OpenGL)");
    log::info!("渲染后端尝试: glow(OpenGL)");

    let attempt_cfg = cfg.clone();
    let attempt_warning = warning.clone();
    let options = native_options(viewport.clone());
    let result = eframe::run_native(
        "DeskNeat",
        options,
        Box::new(move |cc| {
            log_graphics(cc);
            startup::step("DeskApp::new（托盘/热键/监听/首轮扫描）");
            let t_fonts = std::time::Instant::now();
            ui::install_fonts(&cc.egui_ctx);
            log::info!("[启动] 字体安装 {} ms", t_fonts.elapsed().as_millis());
            let app = DeskApp::new(
                cc.egui_ctx.clone(),
                attempt_cfg,
                attempt_warning,
                guard,
                desktop_ready,
            );
            startup::step("DeskApp::new 完成");
            Ok(Box::new(app))
        }),
    );
    match result {
        Ok(()) => {
            log::info!("glow(OpenGL) 已正常退出");
            0
        }
        Err(e) => {
            let msg = format!("glow(OpenGL): {e}");
            log::error!("渲染后端失败 {msg}");
            startup::note(&format!("渲染后端失败: {msg}"));
            startup::fatal(
                deskneat::i18n::tr("图形后端(glow)"),
                &deskneat::i18n::trf(
                    "无法创建 OpenGL 上下文：\n{}\n\n\
                     常见原因：虚拟机/远程桌面只有 Microsoft 基本显示适配器，\
                     没有 OpenGL 3.3；或显卡驱动未安装。\n详见 startup.log。",
                    &[&msg],
                ),
            );
            1
        }
    }
}

fn native_options(viewport: egui::ViewportBuilder) -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    }
}

/// 记录实际使用的 OpenGL 厂商/渲染器/版本，便于排查显卡驱动相关的问题。
fn log_graphics(cc: &eframe::CreationContext<'_>) {
    let Some(gl) = &cc.gl else { return };
    use eframe::glow::HasContext as _;
    // SAFETY: 上下文在创建回调内保证当前有效。
    let info = unsafe {
        format!(
            "vendor={} | renderer={} | version={}",
            gl.get_parameter_string(eframe::glow::VENDOR),
            gl.get_parameter_string(eframe::glow::RENDERER),
            gl.get_parameter_string(eframe::glow::VERSION)
        )
    };
    log::info!("OpenGL: {info}");
    startup::note(&format!("OpenGL: {info}"));
}
