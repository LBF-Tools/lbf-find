// SPDX-License-Identifier: MIT
//! Launcher sources and ranking: calculator, installed apps, Settings pages, system commands,
//! files from the index, and a web-search fallback.

use crate::index::{Index, fold};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Calc,
    App,
    Setting,
    Command,
    File,
    Web,
}

#[derive(Debug, Clone)]
pub struct Item {
    pub kind: Kind,
    pub title: String,
    pub subtitle: String,
    /// What to run: app parsing name, ms-settings URI, command id, file path, URL or calc result.
    pub target: String,
    /// Extra searchable text (other-language title, keywords).
    pub keywords: String,
}

/// (English title, Persian title, URI, keywords)
const SETTINGS: &[(&str, &str, &str, &str)] = &[
    ("Display", "نمایشگر", "ms-settings:display", "screen resolution scale brightness monitor"),
    ("Sound", "صدا", "ms-settings:sound", "audio volume speaker microphone"),
    ("Notifications", "اعلان‌ها", "ms-settings:notifications", "toast alerts"),
    ("Power & sleep", "نیرو و خواب", "ms-settings:powersleep", "battery screen off"),
    ("Battery saver", "صرفه‌جویی باتری", "ms-settings:batterysaver", "power"),
    ("Storage", "فضای ذخیره‌سازی", "ms-settings:storagesense", "disk space cleanup"),
    ("Multitasking", "چندکاری", "ms-settings:multitasking", "snap alt tab"),
    ("Clipboard", "حافظهٔ موقت", "ms-settings:clipboard", "history"),
    ("Night light", "نور شب", "ms-settings:nightlight", "blue light"),
    ("About this PC", "دربارهٔ این رایانه", "ms-settings:about", "system info rename pc version"),
    ("Bluetooth & devices", "بلوتوث و دستگاه‌ها", "ms-settings:bluetooth", "pair headphones"),
    ("Printers & scanners", "چاپگرها و اسکنرها", "ms-settings:printers", "print"),
    ("Mouse", "موس", "ms-settings:mousetouchpad", "touchpad pointer"),
    ("Wi-Fi", "وای‌فای", "ms-settings:network-wifi", "wireless network"),
    ("Network & internet", "شبکه و اینترنت", "ms-settings:network", "ethernet status"),
    ("VPN", "وی‌پی‌ان", "ms-settings:network-vpn", ""),
    ("Proxy", "پراکسی", "ms-settings:network-proxy", ""),
    ("Mobile hotspot", "هات‌اسپات", "ms-settings:network-mobilehotspot", "tethering"),
    ("Background", "پس‌زمینه", "ms-settings:personalization-background", "wallpaper personalization"),
    ("Colors & dark mode", "رنگ‌ها و حالت تیره", "ms-settings:colors", "dark light accent theme"),
    ("Lock screen", "صفحهٔ قفل", "ms-settings:lockscreen", ""),
    ("Themes", "زمینه‌ها", "ms-settings:themes", "personalization"),
    ("Taskbar", "نوار وظیفه", "ms-settings:taskbar", ""),
    ("Installed apps", "برنامه‌های نصب‌شده", "ms-settings:appsfeatures", "uninstall programs"),
    ("Default apps", "برنامه‌های پیش‌فرض", "ms-settings:defaultapps", "open with browser"),
    ("Startup apps", "برنامه‌های راه‌اندازی", "ms-settings:startupapps", "autostart"),
    ("Your info", "اطلاعات شما", "ms-settings:yourinfo", "account"),
    ("Sign-in options", "گزینه‌های ورود", "ms-settings:signinoptions", "password pin hello"),
    ("Date & time", "تاریخ و زمان", "ms-settings:dateandtime", "clock timezone"),
    ("Language & region", "زبان و منطقه", "ms-settings:regionlanguage", "persian farsi"),
    ("Typing & keyboard", "تایپ و صفحه‌کلید", "ms-settings:typing", "keyboard layout"),
    ("Windows Update", "به‌روزرسانی ویندوز", "ms-settings:windowsupdate", "updates"),
    ("Privacy & security", "حریم خصوصی و امنیت", "ms-settings:privacy", ""),
    ("Camera privacy", "حریم خصوصی دوربین", "ms-settings:privacy-webcam", "webcam"),
    ("Microphone privacy", "حریم خصوصی میکروفون", "ms-settings:privacy-microphone", ""),
    ("Location", "موقعیت مکانی", "ms-settings:privacy-location", "gps"),
    ("Accessibility", "دسترس‌پذیری", "ms-settings:easeofaccess", "ease of access"),
    ("Focus", "تمرکز", "ms-settings:quiethours", "do not disturb"),
    ("Recovery", "بازیابی", "ms-settings:recovery", "reset"),
    ("Troubleshoot", "عیب‌یابی", "ms-settings:troubleshoot", ""),
    ("Activation", "فعال‌سازی", "ms-settings:activation", "license key"),
];

/// (id, English, Persian, keywords)
const COMMANDS: &[(&str, &str, &str, &str)] = &[
    ("lock", "Lock", "قفل کردن", "lock screen"),
    ("signout", "Sign out", "خروج از حساب", "logoff log off"),
    ("sleep", "Sleep", "خواب", "suspend"),
    ("restart", "Restart", "راه‌اندازی دوباره", "reboot"),
    ("shutdown", "Shut down", "خاموش کردن", "power off"),
    ("emptybin", "Empty Recycle Bin", "خالی کردن سطل بازیافت", "trash"),
];

pub fn fixed_items(fa: bool) -> Vec<Item> {
    let mut v = Vec::new();
    for (en, faname, uri, kw) in SETTINGS {
        let (title, other) = if fa { (*faname, *en) } else { (*en, *faname) };
        v.push(Item {
            kind: Kind::Setting,
            title: title.into(),
            subtitle: String::new(),
            target: (*uri).into(),
            keywords: format!("{other} {kw} settings تنظیمات"),
        });
    }
    for (id, en, faname, kw) in COMMANDS {
        let (title, other) = if fa { (*faname, *en) } else { (*en, *faname) };
        v.push(Item { kind: Kind::Command, title: title.into(), subtitle: String::new(), target: (*id).into(), keywords: format!("{other} {kw}") });
    }
    v
}

/// Installed apps from the shell's AppsFolder (classic and Store apps). Call on an STA thread.
pub fn apps() -> Vec<Item> {
    use windows::Win32::UI::Shell::*;
    let mut v = Vec::new();
    // SAFETY: shell COM calls with valid arguments; returned strings are freed.
    unsafe {
        let Ok(folder) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) else { return v };
        let Ok(items) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else { return v };
        loop {
            let mut got = [None];
            let mut n = 0;
            if items.Next(&mut got, Some(&mut n)).is_err() || n == 0 {
                break;
            }
            let Some(item) = got[0].take() else { break };
            let name = |kind| {
                item.GetDisplayName(kind).ok().map(|p| {
                    let s = p.to_string().unwrap_or_default();
                    windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
                    s
                })
            };
            let (Some(title), Some(target)) = (name(SIGDN_NORMALDISPLAY), name(SIGDN_DESKTOPABSOLUTEPARSING)) else { continue };
            if title.is_empty() || title.contains("Uninstall") || title.starts_with("ms-resource:") {
                continue;
            }
            v.push(Item { kind: Kind::App, title, subtitle: String::new(), target, keywords: String::new() });
        }
    }
    v.sort_by_key(|a| a.title.to_lowercase());
    v.dedup_by(|a, b| a.title == b.title);
    v
}

/// Match quality of `q` (folded) against `text` (folded): prefix > word start > initials > substring.
fn score(q: &str, text: &str) -> Option<i32> {
    if q.is_empty() {
        return None;
    }
    if text.starts_with(q) {
        return Some(100 - (text.len() as i32 - q.len() as i32).min(20));
    }
    let words: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if words.iter().any(|w| w.starts_with(q)) {
        return Some(75);
    }
    let initials: String = words.iter().filter_map(|w| w.chars().next()).collect();
    if q.chars().count() >= 2 && initials.starts_with(q) {
        return Some(70);
    }
    if text.contains(q) {
        return Some(50);
    }
    // Ignore punctuation: "wifi" finds "Wi-Fi".
    let compact: String = text.chars().filter(|c| c.is_alphanumeric()).collect();
    let cq: String = q.chars().filter(|c| c.is_alphanumeric()).collect();
    if !cq.is_empty() && compact != text && compact.starts_with(&cq) {
        return Some(90);
    }
    None
}

pub struct Sources<'a> {
    pub apps: &'a [Item],
    pub fixed: &'a [Item],
    pub index: Option<&'a Index>,
    pub counts: &'a HashMap<String, u32>,
    pub persian_digits: bool,
}

pub fn search(q: &str, s: &Sources) -> Vec<Item> {
    let q = q.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let fq = fold(q);
    let mut out: Vec<(i32, Item)> = Vec::new();
    // Calculator: only when the input is more than a lone number or word.
    let looks_math = q.chars().any(|c| "+-*/^%()!×÷=<>&|".contains(c)) || q.contains(" in ") || q.contains(" to ") || q.contains(" به ");
    if looks_math && let Ok(v) = lbf_calc_core::evaluate(q) {
        let f = lbf_calc_core::Format { persian_digits: s.persian_digits, group_thousands: true, persian_names: s.persian_digits };
        let shown = lbf_calc_core::format_value(&v, f);
        let plain = lbf_calc_core::format_value(&v, lbf_calc_core::Format::default());
        out.push((1000, Item { kind: Kind::Calc, title: format!("= {shown}"), subtitle: String::new(), target: plain, keywords: String::new() }));
    }
    let boost = |it: &Item| s.counts.get(&it.target).map_or(0, |c| (*c as i32 * 4).min(40));
    for it in s.apps.iter().chain(s.fixed.iter()) {
        let best = score(&fq, &fold(&it.title)).or_else(|| score(&fq, &fold(&it.keywords)).map(|x| x - 20));
        if let Some(sc) = best {
            let kind_bias = match it.kind {
                Kind::App => 10,
                Kind::Setting => 0,
                _ => -5,
            };
            out.push((sc + kind_bias + boost(it), it.clone()));
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.title.len().cmp(&b.1.title.len())));
    out.truncate(12);
    let mut items: Vec<Item> = out.into_iter().map(|(_, i)| i).collect();
    // Files: a few name matches from the index.
    if let Some(idx) = s.index {
        let query = crate::query::Query::parse(q, crate::query::now_filetime());
        if !query.is_empty() {
            for i in query.run(idx).into_iter().take(6) {
                let path = idx.path(i);
                items.push(Item {
                    kind: Kind::File,
                    title: idx.name(i).to_string(),
                    subtitle: idx.folder_of(i).display().to_string(),
                    target: path.display().to_string(),
                    keywords: String::new(),
                });
            }
        }
    }
    items.push(Item { kind: Kind::Web, title: q.to_string(), subtitle: String::new(), target: q.to_string(), keywords: String::new() });
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking() {
        let apps = vec![
            Item { kind: Kind::App, title: "Visual Studio Code".into(), subtitle: String::new(), target: "code".into(), keywords: String::new() },
            Item { kind: Kind::App, title: "Notepad".into(), subtitle: String::new(), target: "np".into(), keywords: String::new() },
        ];
        let fixed = fixed_items(false);
        let counts = HashMap::new();
        let s = Sources { apps: &apps, fixed: &fixed, index: None, counts: &counts, persian_digits: false };
        assert_eq!(search("vsc", &s)[0].title, "Visual Studio Code");
        assert_eq!(search("note", &s)[0].title, "Notepad");
        assert_eq!(search("2+3*4", &s)[0].title, "= 14");
        assert_eq!(search("wifi", &s)[0].target, "ms-settings:network-wifi");
        // Persian name finds the same page from an English UI.
        assert_eq!(search("نمایشگر", &s)[0].target, "ms-settings:display");
        assert_eq!(search("dark mode", &s)[0].target, "ms-settings:colors");
        assert_eq!(search("reboot", &s)[0].target, "restart");
        assert_eq!(search("xyz", &s).last().map(|i| i.kind), Some(Kind::Web));
    }
}
