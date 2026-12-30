// SPDX-License-Identifier: MIT
//! Search window (virtual list), tray icon and hotkey; background index load/build/watch.

use crate::index::{self, BuildProgress, DIR, Index, Shared};
use crate::query::{self, Query};
use crate::watcher::{self, Watch};
use crate::{TOOL, WINDOW_CLASS};
use lbf_core::{AppPaths, settings as cfg};
use lbf_i18n::{Arg, count, format_size, num, tr, tr_args};
use lbf_ui::dialogs::{self, Icon};
use lbf_ui::hotkey::{self, Hotkey};
use lbf_ui::layout::Rect;
use lbf_ui::listview::Align;
use lbf_ui::theme::TextColor;
use lbf_ui::tray::{self, TrayIcon};
use lbf_ui::window::{self, WindowSpec};
use lbf_ui::{Ctl, EditOpts, Flow, Handler, ListView, NMHDR, Win};
use lbf_win::registry::{HKEY_CURRENT_USER, RegKey};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, RwLock};
use std::time::Instant;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::{LVN_GETDISPINFOW, LVN_KEYDOWN, NM_DBLCLK, NM_RCLICK, NMLVKEYDOWN};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL};
use windows::Win32::UI::WindowsAndMessaging::EN_CHANGE;

const ID_SEARCH: u16 = 100;
const ID_LIST: u16 = 101;
const ID_STATUS: u16 = 102;

const MSG_INDEX: u32 = lbf_ui::WM_TOOL + 1;
const MSG_RESULTS: u32 = lbf_ui::WM_TOOL + 2;
const MSG_TRAY: u32 = lbf_ui::WM_TOOL + 3;
const MSG_NAV: u32 = lbf_ui::WM_TOOL + 4;
const MSG_START: u32 = lbf_ui::WM_TOOL + 5;
/// The indexing service's index is in place (searchable); sizes and dates are being filled in.
const MSG_INDEX_SHARED: u32 = lbf_ui::WM_TOOL + 6;
const MSG_FILLED: u32 = lbf_ui::WM_TOOL + 7;
const MSG_REBUILD: u32 = lbf_ui::WM_TOOL + 8;
const TIMER_TICK: usize = 1;
const HOTKEY_ID: i32 = 1;
const HOTKEYS: [&str; 2] = ["Ctrl+Alt+F", "Win+Alt+F"];
const LAUNCHER_ID: i32 = 2;
const LAUNCHER_HOTKEYS: [&str; 2] = ["Alt+Space", "Win+Alt+Space"];
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "LBF Find";

const M_OPEN: u16 = 1;
const M_FOLDER: u16 = 2;
const M_COPY_PATH: u16 = 3;
const M_COPY_NAME: u16 = 4;
const M_GLANCE: u16 = 5;
const M_SHOW: u16 = 900;
const M_REBUILD: u16 = 901;
const M_AUTOSTART: u16 = 902;
const M_ABOUT: u16 = 903;
const M_SERVICE: u16 = 904;
const M_EXIT: u16 = 999;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    /// Path prefixes never indexed (empty by default: everything is indexed).
    exclude: Vec<String>,
    /// Offer the indexing service in the tray menu. Off until it has been tried on more computers.
    offer_service: bool,
}

struct Ui {
    search: Ctl,
    list: ListView,
    status: Ctl,
}

struct App {
    paths: AppPaths,
    settings: Settings,
    roots: Vec<PathBuf>,
    custom_roots: bool,
    index: Shared,
    ready: bool,
    /// For the query service: the index is complete.
    ready_flag: Arc<std::sync::atomic::AtomicBool>,
    ipc_stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Sizes and dates are still being filled in (index came from the service).
    filling: bool,
    building: Option<Arc<BuildProgress>>,
    results: Vec<u32>,
    /// The index the results belong to ([`Index::epoch`]).
    results_epoch: u64,
    last_ms: f64,
    seen_changes: u64,
    watch: Arc<Watch>,
    seen_lost: u64,
    built: Option<Instant>,
    search_tx: Option<Sender<String>>,
    generation: Arc<AtomicU64>,
    ui: Option<Ui>,
    tray: Option<TrayIcon>,
    hotkey: Option<Hotkey>,
    exiting: bool,
    background: bool,
    initial_query: Option<String>,
    taskbar_created: u32,
    watching: bool,
    launcher: Option<Win>,
    launcher_hotkey: Option<Hotkey>,
    open_launcher: bool,
}

pub fn run(paths: AppPaths, args: Vec<String>) {
    let settings: Settings = cfg::load(&paths.settings_file());
    let custom = args
        .iter()
        .position(|a| a == "--roots")
        .and_then(|i| args.get(i + 1))
        .map(|r| r.split(';').filter(|s| !s.is_empty()).map(PathBuf::from).collect::<Vec<_>>());
    let skip: Vec<usize> = args.iter().position(|a| a == "--roots").map(|i| vec![i, i + 1]).unwrap_or_default();
    let initial_query = args.iter().enumerate().filter(|(i, a)| !skip.contains(i) && !a.starts_with("--")).map(|(_, a)| a.clone()).next();
    let app = App {
        paths,
        settings,
        roots: custom.clone().unwrap_or_else(index::fixed_drives),
        custom_roots: custom.is_some(),
        filling: false,
        index: Arc::new(RwLock::new(Index::default())),
        ready: false,
        ready_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        ipc_stop: None,
        building: None,
        results: vec![],
        results_epoch: 0,
        last_ms: 0.0,
        seen_changes: 0,
        watch: Arc::default(),
        seen_lost: 0,
        built: None,
        search_tx: None,
        generation: Arc::new(AtomicU64::new(0)),
        ui: None,
        tray: None,
        hotkey: None,
        exiting: false,
        background: args.iter().any(|a| a == "--background"),
        initial_query,
        taskbar_created: tray::taskbar_created_message(),
        watching: false,
        launcher: None,
        launcher_hotkey: None,
        open_launcher: args.iter().any(|a| a == "--launcher"),
    };
    let spec = WindowSpec {
        class: WINDOW_CLASS.into(),
        title: tr("app-title"),
        width: 980,
        height: 620,
        min_width: 560,
        min_height: 320,
        accept_files: false,
        main: true,
        popup: false,
    };
    if let Ok(w) = window::create(spec, Box::new(app)) {
        lbf_ui::run();
        let _ = w;
    }
}

fn format_date(ft: u64) -> String {
    if ft == 0 {
        return String::new();
    }
    let Some((y, m, d)) = lbf_win::fileinfo::local_date(ft) else { return String::new() };
    if lbf_i18n::lang() == "fa" {
        let j = lbf_calendar::jdn_to_jalali(lbf_calendar::gregorian_to_jdn(lbf_calendar::Date::new(y, m, d)));
        num(format!("{}/{:02}/{:02}", j.year, j.month, j.day))
    } else {
        format!("{y}-{m:02}-{d:02}")
    }
}

/// The service's index covers exactly the drives this window searches.
fn roots_match(idx: &Index, roots: &[PathBuf]) -> bool {
    let mut a: Vec<String> = idx.roots.iter().map(|(p, _)| p.display().to_string().trim_end_matches('\\').to_uppercase()).collect();
    let mut b: Vec<String> = roots.iter().map(|p| p.display().to_string().trim_end_matches('\\').to_uppercase()).collect();
    a.sort();
    b.sort();
    !a.is_empty() && a == b
}

impl App {
    fn snapshot_file(&self) -> PathBuf {
        let key: String = self.roots.iter().map(|r| r.display().to_string()).collect::<Vec<_>>().join(";");
        let h = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
        self.paths.data_dir.join(format!("index-{h:016x}.bin"))
    }

    /// Loads the snapshot (instant results), then rebuilds in the background.
    fn start_index(&mut self, w: Win, use_snapshot: bool) {
        if self.building.is_some() {
            return;
        }
        self.watch.hold();
        self.seen_lost = self.watch.lost.load(Ordering::Relaxed);
        // Recording must have begun before the first folder is read.
        let mut started = None;
        if !self.watching {
            self.watching = true;
            let (tx, rx) = channel();
            for r in self.roots.clone() {
                let (i, k, tx) = (Arc::clone(&self.index), Arc::clone(&self.watch), tx.clone());
                std::thread::spawn(move || watcher::watch(r, i, k, tx));
            }
            started = Some(rx);
        }
        let watch = Arc::clone(&self.watch);
        let snap = self.snapshot_file();
        let roots = self.roots.clone();
        let exclude = self.settings.exclude.clone();
        let progress = Arc::new(BuildProgress { items: AtomicU64::new(0), cancel: AtomicBool::new(false) });
        self.building = Some(Arc::clone(&progress));
        let ui = w.handle();
        let (shared, custom) = (Arc::clone(&self.index), self.custom_roots);
        std::thread::spawn(move || {
            if let Some(rx) = started {
                while rx.recv_timeout(std::time::Duration::from_secs(2)).is_ok() {}
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let threads = std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4);
            // The indexing service, when installed and covering exactly these drives: searchable in about a second.
            if !custom
                && crate::service::service_pid().is_some()
                && let Some(mut idx) = crate::service::fetch(crate::service::PIPE, 3000, true)
                && roots_match(&idx, &roots)
            {
                idx.exclude = index::lower_prefixes(&exclude);
                for e in &exclude {
                    if let Some(i) = idx.lookup(std::path::Path::new(e.trim_end_matches('\\'))) {
                        idx.remove(i);
                    }
                }
                watch.release(&shared, idx);
                ui.signal(MSG_INDEX_SHARED, 0);
                index::fill_details(&shared, threads, &progress);
                if let Some(d) = snap.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                if let Ok(ix) = shared.read() {
                    let _ = ix.save(&snap);
                }
                ui.signal(MSG_FILLED, 0);
                return;
            }
            let mut hint = (0, 0, 0);
            if use_snapshot && let Some(idx) = Index::load(&snap) {
                hint = (idx.entries.len(), idx.names.len(), idx.folded.len());
                if let Ok(mut cur) = shared.write() {
                    let epoch = cur.epoch + 1;
                    *cur = Index { epoch, ..idx };
                }
                ui.signal(MSG_INDEX, 0);
            }
            let idx = index::build(&roots, &exclude, threads, &progress, hint);
            if let Some(d) = snap.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = idx.save(&snap);
            watch.release(&shared, idx);
            ui.signal(MSG_INDEX, 1);
        });
        w.set_timer(TIMER_TICK, 300);
    }

    fn start_search_worker(&mut self, w: Win) {
        let (tx, rx) = channel::<String>();
        let index = Arc::clone(&self.index);
        let generation = Arc::clone(&self.generation);
        let ui = w.handle();
        std::thread::spawn(move || {
            while let Ok(mut q) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    q = newer; // only the latest query matters
                }
                let g = generation.load(Ordering::Relaxed);
                let t = Instant::now();
                let parsed = Query::parse(&q, query::now_filetime());
                let (epoch, res) = index.read().map(|idx| (idx.epoch, if parsed.is_empty() { Vec::new() } else { parsed.run(&idx) })).unwrap_or_default();
                ui.post(MSG_RESULTS, (g, epoch, res, t.elapsed().as_secs_f64() * 1000.0));
            }
        });
        self.search_tx = Some(tx);
    }

    fn search(&self) {
        if let (Some(tx), Some(ui)) = (&self.search_tx, &self.ui) {
            self.generation.fetch_add(1, Ordering::Relaxed);
            let _ = tx.send(ui.search.text());
        }
    }

    fn update_status(&self) {
        let Some(ui) = &self.ui else { return };
        let live = self.index.read().map(|i| i.live).unwrap_or(0);
        let mut s = if self.filling {
            tr_args("indexed-filling", &[("count", Arg::Str(count(live as u64)))])
        } else if !self.ready {
            let n = self.building.as_ref().map(|b| b.items.load(Ordering::Relaxed)).unwrap_or(0);
            tr_args("indexing", &[("count", Arg::Str(count(n.max(live as u64))))])
        } else {
            tr_args("indexed", &[("n", Arg::from(live)), ("count", Arg::Str(count(live as u64)))])
        };
        if !ui.search.text().is_empty() {
            s = format!(
                "{s} · {}",
                tr_args(
                    "results",
                    &[
                        ("n", Arg::from(self.results.len())),
                        ("count", Arg::Str(count(self.results.len() as u64))),
                        ("ms", Arg::Str(num(format!("{:.0}", self.last_ms.max(1.0)))))
                    ]
                )
            );
        } else if self.ready {
            s = format!("{s} · {}", tr("query-help"));
        }
        ui.status.set_text(&s);
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        let Some(ui) = &self.ui else { return vec![] };
        // (Results of an earlier index would name other files.)
        let Some(idx) = self.index.read().ok().filter(|i| i.epoch == self.results_epoch) else { return vec![] };
        ui.list.selected().into_iter().filter_map(|r| self.results.get(r as usize)).map(|i| idx.path(*i)).collect()
    }

    fn open(&self, folder: bool) {
        for p in self.selected_paths().into_iter().take(10) {
            let there = p.symlink_metadata().is_ok();
            if !there {
                if let Some(ui) = &self.ui {
                    ui.status.set_text(&tr_args("gone", &[("path", Arg::from(lbf_i18n::ltr(&p.display().to_string())))]));
                }
            } else if folder {
                lbf_win::fileinfo::reveal(&p);
            } else {
                let _ = lbf_win::process::open_with_shell(&p.display().to_string());
            }
        }
    }

    fn copy_paths(&self, w: Win, names_only: bool) {
        let text: Vec<String> = self
            .selected_paths()
            .iter()
            .map(|p| if names_only { p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { p.display().to_string() })
            .collect();
        if !text.is_empty() {
            lbf_win::clipboard::set_text(Some(w.hwnd), &text.join("\r\n"));
        }
    }

    fn glance_exe() -> Option<PathBuf> {
        let dir = lbf_win::process::exe_dir();
        [dir.join("lbfglance.exe"), dir.join("..").join("LBF Glance").join("lbfglance.exe")].into_iter().find(|p| p.exists())
    }

    fn context_menu(&self, w: Win) {
        let mut items = vec![
            Some((M_OPEN, tr("open"))),
            Some((M_FOLDER, tr("open-folder"))),
            None,
            Some((M_COPY_PATH, tr("copy-path"))),
            Some((M_COPY_NAME, tr("copy-name"))),
        ];
        if Self::glance_exe().is_some() {
            items.push(None);
            items.push(Some((M_GLANCE, tr("preview"))));
        }
        let refs: Vec<tray::MenuItem> = items.iter().map(|i| i.as_ref().map(|(id, s)| (*id, s.as_str()))).collect();
        match tray::popup_menu(w.hwnd, &refs) {
            Some(M_OPEN) => self.open(false),
            Some(M_FOLDER) => self.open(true),
            Some(M_COPY_PATH) => self.copy_paths(w, false),
            Some(M_COPY_NAME) => self.copy_paths(w, true),
            Some(M_GLANCE) => {
                if let (Some(exe), Some(p)) = (Self::glance_exe(), self.selected_paths().first()) {
                    let _ = lbf_win::process::shell_execute(Some(w.hwnd), "open", &exe.display().to_string(), &[p.display().to_string()]);
                }
            }
            _ => {}
        }
    }

    fn show(&self, w: Win) {
        window::show(w);
        w.activate();
        if let Some(ui) = &self.ui {
            ui.search.focus();
            // Select all so typing replaces the previous query.
            ui.search.select_all();
        }
    }

    fn show_launcher(&self) {
        if let Some(l) = self.launcher {
            l.handle().signal(crate::launcher_ui::MSG_SHOW, 0);
        }
    }

    fn autostart_enabled() -> bool {
        lbf_win::registry::read_string(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE).is_some()
    }

    fn set_autostart(on: bool) {
        if let Ok(k) = RegKey::create(HKEY_CURRENT_USER, RUN_KEY) {
            if on {
                let exe = lbf_win::process::current_exe().display().to_string();
                let _ = k.set_string(RUN_VALUE, &format!("\"{exe}\" --background"));
            } else {
                let _ = k.delete_value(RUN_VALUE);
            }
        }
    }

    /// Installs or removes the indexing service (one elevation prompt), then rebuilds once it is up.
    fn service_setup(&mut self, w: Win) {
        let installed = crate::service::is_installed();
        let ask = tr(if installed { "service-remove-ask" } else { "service-install-ask" });
        if !dialogs::ask_yes_no(None, &ask, &tr("app-title")) {
            return;
        }
        let arg = if installed { "--uninstall-service" } else { "--install-service" };
        let exe = lbf_win::process::current_exe().display().to_string();
        if lbf_win::process::shell_execute(Some(w.hwnd), "runas", &exe, &[arg.to_string()]).is_err() {
            return; // cancelled at the prompt
        }
        let h = w.handle();
        std::thread::spawn(move || {
            for _ in 0..60 {
                std::thread::sleep(std::time::Duration::from_millis(500));
                if crate::service::service_pid().is_some() != installed {
                    h.signal(MSG_REBUILD, 0);
                    return;
                }
            }
        });
    }

    fn tray_menu(&mut self, w: Win) {
        let check = |b: bool, s: String| if b { format!("✓ {s}") } else { s };
        let show = match &self.hotkey {
            Some(h) => format!("{}\t{}", tr("menu-show"), h.label()),
            None => tr("menu-show"),
        };
        let service = crate::service::is_installed();
        let mut items = vec![
            Some((M_SHOW, show)),
            Some((M_REBUILD, tr("menu-rebuild"))),
            None,
            Some((M_AUTOSTART, check(Self::autostart_enabled(), tr("menu-autostart")))),
            Some((M_ABOUT, tr("menu-about"))),
            Some((M_EXIT, tr("menu-exit"))),
        ];
        if service || self.settings.offer_service {
            items.insert(2, Some((M_SERVICE, check(service, tr("menu-service")))));
        }
        let refs: Vec<tray::MenuItem> = items.iter().map(|i| i.as_ref().map(|(id, s)| (*id, s.as_str()))).collect();
        match tray::popup_menu(w.hwnd, &refs) {
            Some(M_SHOW) => self.show(w),
            Some(M_REBUILD) => {
                if self.building.is_none() {
                    self.ready = false;
                    self.start_index(w, false);
                }
            }
            Some(M_AUTOSTART) => Self::set_autostart(!Self::autostart_enabled()),
            Some(M_SERVICE) => self.service_setup(w),
            Some(M_ABOUT) => {
                let text = tr_args("about-text", &[("name", Arg::from(TOOL.name)), ("version", Arg::from(TOOL.version))]);
                dialogs::message(None, &text, &tr("about"), Icon::Info);
            }
            Some(M_EXIT) => {
                self.exiting = true;
                w.close();
            }
            _ => {}
        }
    }
}

impl Handler for App {
    fn on_create(&mut self, w: Win) {
        let search = Ctl::edit(w, ID_SEARCH, self.initial_query.as_deref().unwrap_or(""), EditOpts::default());
        search.set_cue(&tr("search-cue"));
        lbf_ui::controls::forward_nav_keys(search, MSG_NAV);
        let list = ListView::create_virtual(w, ID_LIST);
        list.set_columns(&[
            (tr("col-name"), w.s(280), Align::Start),
            (tr("col-folder"), w.s(420), Align::Start),
            (tr("col-size"), w.s(90), Align::End),
            (tr("col-modified"), w.s(110), Align::Start),
        ]);
        let status = Ctl::label(w, ID_STATUS, "");
        status.set_color(Some(TextColor::Muted));
        self.ui = Some(Ui { search, list, status });
        if !self.background {
            self.show(w);
        }
        self.update_status();
        // Everything else after the window is on screen.
        w.handle().signal(MSG_START, 0);
    }

    fn layout(&mut self, w: Win, client: Rect) {
        let Some(ui) = &self.ui else { return };
        let mut f = Flow::new(client, w.dpi(), 10, 8);
        let lh = f.line_h();
        let rest = f.remaining();
        f.place_edit(&ui.search, rest);
        f.newline();
        let h = client.h - f.y - lh - f.gap - f.s(10);
        f.place_fill(&ui.list.ctl(), h.max(f.s(60)));
        f.newline();
        f.place_fill(&ui.status, lh);
    }

    fn on_command(&mut self, w: Win, id: u16, code: u16) {
        match id {
            ID_SEARCH if code == EN_CHANGE as u16 => self.search(),
            1 => {
                // Enter in the search box: open the first (or selected) result.
                if let Some(ui) = &self.ui
                    && ui.list.selected().is_empty()
                    && !self.results.is_empty()
                {
                    ui.list.select_only(0);
                }
                // SAFETY: key-state query.
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                self.open(ctrl);
            }
            2 => w.set_visible(false),
            _ => {}
        }
    }

    fn on_notify(&mut self, w: Win, nm: &NMHDR, lparam: LPARAM) -> Option<LRESULT> {
        if nm.idFrom != ID_LIST as usize {
            return None;
        }
        match nm.code {
            LVN_GETDISPINFOW => {
                if let Ok(idx) = self.index.read() {
                    ListView::fill_dispinfo(lparam, |row, col| {
                        let Some(&i) = self.results.get(row).filter(|_| idx.epoch == self.results_epoch) else { return String::new() };
                        let e = &idx.entries[i as usize];
                        match col {
                            0 => lbf_i18n::ltr(idx.name(i)),
                            1 => lbf_i18n::ltr(&idx.folder_of(i).display().to_string()),
                            2 if e.flags & DIR == 0 => format_size(e.size),
                            3 => format_date(e.mtime),
                            _ => String::new(),
                        }
                    });
                }
                Some(LRESULT(0))
            }
            NM_DBLCLK => {
                self.open(false);
                Some(LRESULT(0))
            }
            NM_RCLICK => {
                self.context_menu(w);
                Some(LRESULT(0))
            }
            LVN_KEYDOWN => {
                // SAFETY: LVN_KEYDOWN carries an NMLVKEYDOWN.
                let vk = unsafe { (*(lparam.0 as *const NMLVKEYDOWN)).wVKey };
                // SAFETY: key-state query.
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                match (vk, ctrl) {
                    (0x0D, c) => self.open(c),
                    (0x43, true) => self.copy_paths(w, false),
                    _ => {}
                }
                None
            }
            _ => None,
        }
    }

    fn on_hotkey(&mut self, w: Win, id: i32) {
        if id == LAUNCHER_ID {
            self.show_launcher();
        } else {
            self.show(w);
        }
    }

    fn on_timer(&mut self, w: Win, _id: usize) {
        // Changes were lost, or the index is full of deleted entries: build it again, but not all the time.
        let lost = self.watch.lost.load(Ordering::Relaxed) != self.seen_lost;
        let stale = || self.index.read().is_ok_and(|i| i.entries.len() > i.live + i.live / 4 + 200_000);
        if self.building.is_none() && self.built.is_some_and(|t| t.elapsed().as_secs() >= 30) && (lost || stale()) {
            self.start_index(w, false);
        }
        // Live changes: refresh the current query (cheap) when the index changed.
        let c = self.watch.changes.load(Ordering::Relaxed);
        if c != self.seen_changes {
            self.seen_changes = c;
            if self.ui.as_ref().is_some_and(|u| !u.search.text().is_empty()) {
                self.search();
            }
        }
        self.update_status();
    }

    fn on_app(&mut self, w: Win, msg: u32, wparam: WPARAM, lparam: LPARAM) {
        match msg {
            MSG_INDEX => {
                index::release_free_memory();
                self.results.clear();
                if let Some(ui) = &self.ui {
                    ui.list.set_item_count(0);
                }
                if wparam.0 == 1 {
                    self.ready = true;
                    self.ready_flag.store(true, Ordering::Relaxed);
                    self.building = None;
                    self.built = Some(Instant::now());
                }
                self.search();
                self.update_status();
            }
            MSG_INDEX_SHARED => {
                index::release_free_memory();
                self.results.clear();
                if let Some(ui) = &self.ui {
                    ui.list.set_item_count(0);
                }
                self.ready = true;
                self.filling = true;
                self.search();
                self.update_status();
            }
            MSG_FILLED => {
                self.ready_flag.store(true, Ordering::Relaxed);
                self.filling = false;
                self.building = None;
                self.built = Some(Instant::now());
                self.search();
                self.update_status();
            }
            MSG_REBUILD => {
                if self.building.is_none() {
                    self.ready = false;
                    self.start_index(w, false);
                }
            }
            MSG_START => {
                // Other tools (LBF Files) search through this index.
                if self.ipc_stop.is_none() {
                    self.ipc_stop = Some(crate::ipc::start(Arc::clone(&self.index), Arc::clone(&self.ready_flag)));
                }
                // Automated tests must not take hotkeys away from whoever is using the machine.
                for c in HOTKEYS.iter().filter(|_| !window::no_activate()) {
                    if let Some(h) = Hotkey::parse(c)
                        && hotkey::register(w.hwnd, HOTKEY_ID, h)
                    {
                        self.hotkey = Some(h);
                        break;
                    }
                }
                let tip = match &self.hotkey {
                    Some(h) => tr_args("tray-tip", &[("hotkey", Arg::from(h.label()))]),
                    None => tr("app-title"),
                };
                self.tray = Some(TrayIcon::add(w.hwnd, 1, MSG_TRAY, window::app_icon(true, w.dpi()), &tip));
                self.start_search_worker(w);
                for c in LAUNCHER_HOTKEYS.iter().filter(|_| !window::no_activate()) {
                    if let Some(h) = Hotkey::parse(c).filter(|h| hotkey::register(w.hwnd, LAUNCHER_ID, *h)) {
                        self.launcher_hotkey = Some(h);
                        break;
                    }
                }
                self.launcher = crate::launcher_ui::create(Arc::clone(&self.index), self.paths.clone());
                if self.open_launcher {
                    self.show_launcher();
                }
                self.start_index(w, true);
                self.search();
            }
            MSG_RESULTS => {
                // SAFETY: MSG_RESULTS is only posted with (u64, u64, Vec<u32>, f64).
                let (g, epoch, res, ms) = unsafe { lbf_ui::post::take::<(u64, u64, Vec<u32>, f64)>(lparam) };
                if g == self.generation.load(Ordering::Relaxed) {
                    self.results = res;
                    self.results_epoch = epoch;
                    self.last_ms = ms;
                    if let Some(ui) = &self.ui {
                        ui.list.set_item_count(self.results.len());
                    }
                    self.update_status();
                }
            }
            MSG_NAV => {
                if let Some(ui) = &self.ui
                    && matches!(wparam.0 as u32, 0x28 | 0x22)
                    && !self.results.is_empty()
                {
                    ui.list.select_only(0);
                    ui.list.ctl().focus();
                }
            }
            MSG_TRAY => match (lparam.0 & 0xFFFF) as u32 {
                0x0202 | 0x0400 => self.show(w),
                0x007B | 0x0205 => self.tray_menu(w),
                _ => {}
            },
            m if m == self.taskbar_created => {
                let tip = tr("app-title");
                self.tray = Some(TrayIcon::add(w.hwnd, 1, MSG_TRAY, window::app_icon(true, w.dpi()), &tip));
            }
            _ => {}
        }
    }

    fn on_forwarded_args(&mut self, w: Win, args: Vec<String>) {
        if args.iter().any(|a| a == "--launcher") {
            self.show_launcher();
            return;
        }
        if let Some(q) = args.iter().find(|a| !a.starts_with("--"))
            && let Some(ui) = &self.ui
        {
            ui.search.set_text(q);
        }
        self.show(w);
    }

    fn on_close(&mut self, w: Win) -> bool {
        if self.exiting {
            return true;
        }
        w.set_visible(false);
        false
    }

    fn on_destroy(&mut self, w: Win) {
        if let Some(s) = self.ipc_stop.take() {
            s.store(true, Ordering::Relaxed);
            lbf_ipc::wake(&lbf_ipc::pipe_name(lbf_ipc::find::SERVICE));
        }
        hotkey::unregister(w.hwnd, HOTKEY_ID);
        hotkey::unregister(w.hwnd, LAUNCHER_ID);
        self.tray = None;
        // Save live changes for the next start.
        if self.ready
            && let Ok(idx) = self.index.read()
        {
            let _ = idx.save(&self.snapshot_file());
        }
    }
}
