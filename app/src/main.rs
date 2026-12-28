// SPDX-License-Identifier: MIT
//! LBF Find — instant file search across all fixed drives.
//!
//! `lbffind [--background] [--roots "C:\a;D:\b"] [query]`
#![windows_subsystem = "windows"]

mod gui;
mod index;
mod ipc;
mod launcher;
mod launcher_ui;
mod query;
mod service;
mod usn;
mod watcher;

use lbf_core::{AppPaths, CommonSettings, ToolInfo, settings as cfg, single_instance};

pub const TOOL: ToolInfo = ToolInfo { id: "find", name: "LBF Find", version: env!("CARGO_PKG_VERSION") };
pub const WINDOW_CLASS: &str = "LBF.Find.Main";
const FTL: &[(&str, &str)] = &[("en", include_str!("../i18n/en/lbffind.ftl")), ("fa", include_str!("../i18n/fa/lbffind.ftl"))];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The optional indexing service and its (elevated) set-up.
    if args.iter().any(|a| a == "--service") {
        service::run_service();
        return;
    }
    let setup = if args.iter().any(|a| a == "--install-service") {
        Some(service::install())
    } else if args.iter().any(|a| a == "--uninstall-service") {
        Some(service::uninstall())
    } else {
        None
    };
    if let Some(r) = setup {
        if let Err(e) = r {
            lbf_ui::dialogs::message(None, &e, TOOL.name, lbf_ui::dialogs::Icon::Error);
        }
        return;
    }
    let paths = AppPaths::new(TOOL.id);
    let mut common: CommonSettings = cfg::load(&paths.common_file);
    if let Ok(l) = std::env::var("LBF_LANG") {
        common.language = Some(l);
    }
    match std::env::var("LBF_THEME").as_deref() {
        Ok("dark") => common.theme = lbf_core::ThemePref::Dark,
        Ok("light") => common.theme = lbf_core::ThemePref::Light,
        _ => {}
    }
    lbf_i18n::init(FTL, common.language.as_deref());
    lbf_core::crash::install(TOOL, &paths);
    let instance = single_instance::SingleInstance::acquire(TOOL.id);
    if !instance.is_primary() {
        single_instance::forward_to_primary(WINDOW_CLASS, &args);
        return;
    }
    let _com = lbf_win::com::ComGuard::sta();
    lbf_ui::init(common.theme);
    gui::run(paths, args);
}
