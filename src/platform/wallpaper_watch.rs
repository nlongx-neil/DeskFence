//! 壁纸变更监听：低频轮询「转码壁纸文件 + 摆放方式」的指纹。
//!
//! `WM_SETTINGCHANGE` 并不保证覆盖所有换壁纸途径（尤其幻灯片轮播），这里用
//! 3s 一次的轮询兜底：只读 `metadata` 与几个注册表值，开销可忽略；指纹变化时
//! 通过事件通道唤醒 UI 线程重新采样。线程用条件变量等待，退出时不必等满周期。

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::events::{BgEvent, EventSink};

/// 轮询周期。幻灯片最短间隔为 1 分钟，3s 足够及时又不浪费。
const POLL: Duration = Duration::from_secs(3);

/// 监听句柄：`Drop` 时停止线程并 join，不残留后台线程。
pub struct WallpaperWatcher {
    stop: Arc<(Mutex<bool>, Condvar)>,
    join: Option<JoinHandle<()>>,
}

impl WallpaperWatcher {
    pub fn shutdown(&mut self) {
        if let Some(join) = self.join.take() {
            if let Ok(mut stopped) = self.stop.0.lock() {
                *stopped = true;
            }
            self.stop.1.notify_all();
            if join.join().is_err() {
                log::warn!("壁纸监听线程异常退出");
            }
        }
    }
}

impl Drop for WallpaperWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 启动轮询；线程创建失败时返回 `None`（仍可依赖 `WM_SETTINGCHANGE`）。
pub fn spawn(sink: EventSink) -> Option<WallpaperWatcher> {
    let stop = Arc::new((Mutex::new(false), Condvar::new()));
    let worker_stop = stop.clone();
    let spawned = std::thread::Builder::new()
        .name("wallpaper-watch".into())
        .spawn(move || run(&worker_stop, sink));
    match spawned {
        Ok(join) => {
            log::info!("壁纸监听已启动：{}s 轮询指纹", POLL.as_secs());
            Some(WallpaperWatcher {
                stop,
                join: Some(join),
            })
        }
        Err(e) => {
            log::warn!("壁纸监听线程启动失败（{e}），仅依赖系统设置变更消息");
            None
        }
    }
}

fn run(stop: &(Mutex<bool>, Condvar), sink: EventSink) {
    let mut last = crate::platform::wallpaper::fingerprint();
    loop {
        let Ok(guard) = stop.0.lock() else {
            break;
        };
        let Ok((guard, _)) = stop.1.wait_timeout(guard, POLL) else {
            break;
        };
        let stopped = *guard;
        drop(guard);
        if stopped {
            break;
        }
        let now = crate::platform::wallpaper::fingerprint();
        if now != last {
            last = now;
            log::info!("壁纸指纹变化，重新采样盒子文字颜色");
            sink.emit(BgEvent::WallpaperChanged);
        }
    }
}
