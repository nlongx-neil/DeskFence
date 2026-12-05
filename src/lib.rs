//! DeskNeat 库根：桌面整理与剪贴板历史的可测试核心。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod app;
pub mod boxstore;
pub mod brand;
pub mod clipboard;
pub mod config;
pub mod display;
pub mod events;
pub mod fileops;
pub mod i18n;
pub mod logging;
pub mod member_probe;
pub mod migration;
pub mod model;
pub mod platform;
pub mod preview;
pub mod preview_archive;
pub mod preview_executable;
pub mod preview_markdown;
pub mod preview_shortcut;
pub mod reminder;
pub mod screenshot;
pub mod session;
pub mod software;
pub mod startup;
pub mod startup_gate;
pub mod ui;
pub mod util;
pub mod watcher;
