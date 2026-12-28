// SPDX-License-Identifier: MIT
//! The launcher popup: one line to start apps, open Settings pages, run commands, calculate,
//! open files or search the web.

use crate::index::Shared;
use crate::launcher::{self, Item, Kind, Sources};
use lbf_core::{AppPaths, settings as cfg};
use lbf_i18n::tr;
use lbf_ui::font::FontKind;
use lbf_ui::layout::Rect;
use lbf_ui::listview::Align;
use lbf_ui::theme::TextColor;
use lbf_ui::window::{self, WindowSpec};
use lbf_ui::{Ctl, EditOpts, Flow, Handler, ListView, NMHDR, Win};
use std::collections::HashMap;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::{NM_CUSTOMDRAW, NM_DBLCLK};
use windows::Win32::UI::WindowsAndMessaging::EN_CHANGE;

pub const CLASS: &str = "LBF.Find.Launcher";
pub const MSG_SHOW: u32 = lbf_ui::WM_TOOL + 30;
const MSG_APPS: u32 = lbf_ui::WM_TOOL + 31;
const MSG_NAV: u32 = lbf_ui::WM_TOOL + 32;
const ID_INPUT: u16 = 100;
const ID_LIST: u16 = 101;
const ID_HINT: u16 = 102;

struct Ui {
    input: Ctl,
    list: ListView,
    hint: Ctl,
}

pub struct Launcher {
    index: Shared,
    paths: AppPaths,
    apps: Vec<Item>,
    apps_loading: bool,
    fixed: Vec<Item>,
    counts: HashMap<String, u32>,
    items: Vec<Item>,
    ui: Option<Ui>,
}

pub fn create(index: Shared, paths: AppPaths) -> Option<Win> {
    let counts: HashMap<String, u32> = cfg::load(&paths.config_dir.join("launcher.toml"));
    let fa = lbf_i18n::lang() == "fa";
    let l = Launcher { index, paths, apps: vec![], apps_loading: false, fixed: launcher::fixed_items(fa), counts, items: vec![], ui: None };
    let spec = WindowSpec {
        class: CLASS.into(),
        title: tr("launcher-title"),
        width: 640,
        height: 430,
        min_width: 400,
        min_height: 200,
        accept_files: false,
        main: false,
        popup: true,
    };
    window::create(spec, Box::new(l)).ok()
}

fn kind_label(k: Kind) -> String {
    tr(match k {
        Kind::Calc => "kind-calc",
        Kind::App => "kind-app",
        Kind::Setting => "kind-setting",
        Kind::Command => "kind-command",
        Kind::File => "kind-file",
        Kind::Web => "kind-web",
    })
}

fn url_encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

impl Launcher {
    fn refresh(&mut self) {
        let Some(ui) = &self.ui else { return };
        let q = ui.input.text();
        let idx = self.index.read().ok();
        let fa = lbf_i18n::lang() == "fa";
        let s = Sources { apps: &self.apps, fixed: &self.fixed, index: idx.as_deref().filter(|i| i.live > 0), counts: &self.counts, persian_digits: fa };
        self.items = launcher::search(&q, &s);
        drop(idx);
        ui.list.clear();
        for it in &self.items {
            let title = match it.kind {
                Kind::Web => format!("{} “{}”", tr("web-search"), it.title),
                _ => it.title.clone(),
            };
            let sub = if it.subtitle.is_empty() { kind_label(it.kind) } else { lbf_i18n::ltr(&it.subtitle) };
            ui.list.push_row(&[&title, &sub]);
        }
        if !self.items.is_empty() {
            ui.list.select_only(0);
        }
    }

    fn selected(&self) -> Option<Item> {
        let ui = self.ui.as_ref()?;
        let i = ui.list.selected().first().map(|i| *i as usize).unwrap_or(0);
        self.items.get(i).cloned()
    }

    fn run(&mut self, w: Win) {
        let Some(it) = self.selected() else { return };
        let confirm = |key: &str| lbf_ui::dialogs::ask_yes_no(Some(w.hwnd), &tr(key), &tr("launcher-title"));
        w.set_visible(false);
        match it.kind {
            Kind::Calc => {
                lbf_win::clipboard::set_text(Some(w.hwnd), &it.target);
            }
            Kind::App => {
                let _ = lbf_win::process::open_with_shell(&format!("shell:AppsFolder\\{}", it.target));
            }
            Kind::Setting | Kind::File => {
                let _ = lbf_win::process::open_with_shell(&it.target);
            }
            Kind::Web => {
                let _ = lbf_win::process::open_with_shell(&format!("https://duckduckgo.com/?q={}", url_encode(&it.target)));
            }
            Kind::Command => {
                // SAFETY: documented session/power APIs, after confirmation where it matters.
                unsafe {
                    match it.target.as_str() {
                        "lock" => {
                            let _ = windows::Win32::System::Shutdown::LockWorkStation();
                        }
                        "signout" if confirm("confirm-signout") => {
                            let _ = windows::Win32::System::Shutdown::ExitWindowsEx(
                                windows::Win32::System::Shutdown::EWX_LOGOFF,
                                windows::Win32::System::Shutdown::SHUTDOWN_REASON(0),
                            );
                        }
                        "sleep" if confirm("confirm-sleep") => {
                            let _ = windows::Win32::System::Power::SetSuspendState(0, 0, 0);
                        }
                        "restart" if confirm("confirm-restart") => {
                            let _ = lbf_win::process::shell_execute(None, "open", "shutdown.exe", &["/r".into(), "/t".into(), "0".into()]);
                        }
                        "shutdown" if confirm("confirm-shutdown") => {
                            let _ = lbf_win::process::shell_execute(None, "open", "shutdown.exe", &["/s".into(), "/t".into(), "0".into()]);
                        }
                        "emptybin" => {
                            let _ = windows::Win32::UI::Shell::SHEmptyRecycleBinW(Some(w.hwnd), None, 0);
                        }
                        _ => {}
                    }
                }
            }
        }
        if it.kind != Kind::Web && it.kind != Kind::Calc {
            *self.counts.entry(it.target).or_default() += 1;
            let _ = cfg::save(&self.paths.config_dir.join("launcher.toml"), &self.counts);
        }
    }

    fn show(&mut self, w: Win) {
        let (cx, cy) = window::cursor_pos();
        let a = window::work_area_at(cx, cy);
        let (lw, lh) = (w.s(640), w.s(430));
        w.set_bounds(Rect::new(a.x + (a.w - lw) / 2, a.y + a.h / 5, lw, lh));
        // WM_SIZE from inside a handler is skipped by the re-entrancy guard: lay out explicitly.
        let r = w.client_rect();
        self.layout(w, r);
        w.set_visible(true);
        w.activate();
        if let Some(ui) = &self.ui {
            ui.input.focus();
            ui.input.select_all();
        }
        if self.apps.is_empty() && !self.apps_loading {
            self.apps_loading = true;
            let h = w.handle();
            std::thread::spawn(move || {
                let _com = lbf_win::com::ComGuard::sta();
                h.post(MSG_APPS, launcher::apps());
            });
        }
    }
}

impl Handler for Launcher {
    fn on_create(&mut self, w: Win) {
        w.round_corners();
        let input = Ctl::edit(w, ID_INPUT, "", EditOpts::default());
        input.set_font_kind(w.dpi(), FontKind::Heading);
        input.set_cue(&tr("launcher-cue"));
        lbf_ui::controls::forward_nav_keys(input, MSG_NAV);
        let list = ListView::create(w, ID_LIST);
        list.set_columns(&[(String::new(), w.s(440), Align::Start), (String::new(), w.s(150), Align::Start)]);
        list.hide_header();
        let hint = Ctl::label(w, ID_HINT, &tr("launcher-hint"));
        hint.set_color(Some(TextColor::Muted));
        self.ui = Some(Ui { input, list, hint });
    }

    fn layout(&mut self, w: Win, client: Rect) {
        let Some(ui) = &self.ui else { return };
        let mut f = Flow::new(client, w.dpi(), 12, 8);
        let lh = f.line_h();
        let rest = f.remaining();
        f.place_edit(&ui.input, rest);
        f.newline();
        let h = client.h - f.y - lh - f.gap - f.s(12);
        f.place_fill(&ui.list.ctl(), h.max(f.s(60)));
        let lw = client.w - f.s(24) - f.s(22);
        ui.list.set_column_width(1, f.s(130));
        ui.list.set_column_width(0, (lw - f.s(130)).max(f.s(100)));
        f.newline();
        f.place_fill(&ui.hint, lh);
    }

    fn on_command(&mut self, w: Win, id: u16, code: u16) {
        match id {
            ID_INPUT if code == EN_CHANGE as u16 => self.refresh(),
            1 => self.run(w),
            2 => w.set_visible(false),
            _ => {}
        }
    }

    fn on_notify(&mut self, w: Win, nm: &NMHDR, lparam: LPARAM) -> Option<LRESULT> {
        if nm.idFrom != ID_LIST as usize {
            return None;
        }
        match nm.code {
            NM_CUSTOMDRAW => Some(self.ui.as_ref()?.list.custom_draw(lparam, None)),
            NM_DBLCLK => {
                self.run(w);
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    fn on_app(&mut self, w: Win, msg: u32, wparam: WPARAM, lparam: LPARAM) {
        match msg {
            MSG_SHOW => self.show(w),
            MSG_APPS => {
                // SAFETY: MSG_APPS is only posted with Vec<Item>.
                self.apps = unsafe { lbf_ui::post::take::<Vec<Item>>(lparam) };
                self.refresh();
            }
            MSG_NAV => {
                let Some(ui) = &self.ui else { return };
                let n = self.items.len() as i32;
                if n == 0 {
                    return;
                }
                let cur = ui.list.selected().first().copied().unwrap_or(0);
                let next = match wparam.0 as u32 {
                    0x26 => (cur - 1).max(0),
                    0x28 => (cur + 1).min(n - 1),
                    0x21 => 0,
                    0x22 => n - 1,
                    _ => cur,
                };
                ui.list.select_only(next);
            }
            _ => {}
        }
    }

    fn on_activate(&mut self, w: Win, active: bool) {
        if !active && w.is_visible() && !window::no_activate() {
            w.set_visible(false);
        }
    }

    fn on_close(&mut self, w: Win) -> bool {
        w.set_visible(false);
        false
    }
}
