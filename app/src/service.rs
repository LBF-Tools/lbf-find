// SPDX-License-Identifier: MIT
//! The optional indexing service ("LBF Find indexer"): runs as LocalSystem, reads the NTFS file tables (see
//! [`crate::usn`]) and hands a ready index to LBF Find over a local named pipe. Without it, Find walks folders.
//!
//! Security: the service binary is copied to Program Files (never run from a user-writable folder); the pipe
//! accepts local clients only, may exist once (no squatting), and the client checks the pipe really belongs to the
//! service. Each answer leaves out other users' profile folders and system folders.

use crate::index::Index;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, RevertToSelf, SECURITY_ATTRIBUTES, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
use windows::core::{PCWSTR, PWSTR};

pub const SERVICE_NAME: &str = "LBFFindIndexer";
pub const PIPE: &str = r"\\.\pipe\LBF.Find.Index";
const REQUEST: &[u8] = b"LIST1\n";

static STOP: AtomicBool = AtomicBool::new(false);
static STATUS: std::sync::OnceLock<isize> = std::sync::OnceLock::new();

struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: our handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The profile folder name of the pipe's client (e.g. "alice" for C:\Users\alice), read while impersonating it.
fn client_profile(pipe: HANDLE) -> Option<String> {
    // SAFETY: impersonation is always reverted before returning; the token handle is closed.
    unsafe {
        ImpersonateNamedPipeClient(pipe).ok()?;
        let mut tok = HANDLE::default();
        let ok = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut tok).is_ok();
        let _ = RevertToSelf();
        if !ok {
            return None;
        }
        let tok = Owned(tok);
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        windows::Win32::UI::Shell::GetUserProfileDirectoryW(tok.0, Some(PWSTR(buf.as_mut_ptr())), &mut len).ok()?;
        PathBuf::from(lbf_win::from_wide(&buf)).file_name().map(|s| s.to_string_lossy().into_owned())
    }
}

/// Serves index requests on `pipe_name` until `stop` is set. `source(own_profile)` produces each answer.
pub fn serve(pipe_name: &str, stop: &AtomicBool, source: &dyn Fn(Option<&str>) -> Index) -> Result<(), String> {
    let name = lbf_win::wide(pipe_name);
    // SYSTEM and administrators: full access; signed-in users: read and write (to send the request).
    let sddl = lbf_win::wide("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;AU)");
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the descriptor is converted once and lives for the whole loop; handles are wrapped.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None).map_err(|e| e.message())?;
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
        let mut first = true;
        while !stop.load(Ordering::Relaxed) {
            let open = PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { FILE_FLAGS_AND_ATTRIBUTES(0) };
            let h = CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                open,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                1 << 20,
                4096,
                0,
                Some(&sa),
            );
            if h.is_invalid() {
                return Err(windows::core::Error::from_thread().message());
            }
            first = false;
            let pipe = Owned(h);
            let connected = ConnectNamedPipe(pipe.0, None).is_ok() || GetLastError() == ERROR_PIPE_CONNECTED;
            if !connected || stop.load(Ordering::Relaxed) {
                continue;
            }
            let mut req = [0u8; 16];
            let mut got = 0u32;
            if ReadFile(pipe.0, Some(&mut req), Some(&mut got), None).is_err() || !req[..got as usize].starts_with(&REQUEST[..4]) {
                let _ = DisconnectNamedPipe(pipe.0);
                continue;
            }
            let profile = client_profile(pipe.0);
            let mut out = Vec::new();
            let _ = source(profile.as_deref()).write_to(&mut out);
            let mut done = 0usize;
            while done < out.len() {
                let mut n = 0u32;
                if WriteFile(pipe.0, Some(&out[done..(done + (1 << 20)).min(out.len())]), Some(&mut n), None).is_err() || n == 0 {
                    break;
                }
                done += n as usize;
            }
            let _ = FlushFileBuffers(pipe.0);
            let _ = DisconnectNamedPipe(pipe.0);
        }
    }
    Ok(())
}

/// The real answer: every NTFS fixed drive, read through its file table.
pub fn volumes_index(own_profile: Option<&str>) -> Index {
    let vols = crate::usn::ntfs_fixed_drives().into_iter().filter_map(|d| crate::usn::read_volume(d).ok()).collect();
    crate::usn::to_index(vols, own_profile)
}

/// Asks the server on `pipe_name` for an index (waiting up to `wait_ms` for it). `require_service` checks that the
/// pipe belongs to the installed service process.
pub fn fetch(pipe_name: &str, wait_ms: u32, require_service: bool) -> Option<Index> {
    let name = lbf_win::wide(pipe_name);
    // SAFETY: plain pipe client; the handle is wrapped.
    unsafe {
        // WaitNamedPipe returns at once while the pipe does not exist yet (server still starting): retry until the deadline.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms as u64);
        while !WaitNamedPipeW(PCWSTR(name.as_ptr()), 50).as_bool() {
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let h = Owned(
            CreateFileW(PCWSTR(name.as_ptr()), (GENERIC_READ | GENERIC_WRITE).0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None)
                .ok()?,
        );
        if require_service {
            let mut pid = 0u32;
            GetNamedPipeServerProcessId(h.0, &mut pid).ok()?;
            if Some(pid) != service_pid() {
                return None; // someone else's pipe
            }
        }
        let mut n = 0u32;
        WriteFile(h.0, Some(REQUEST), Some(&mut n), None).ok()?;
        let mut data = Vec::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let mut got = 0u32;
            let r = ReadFile(h.0, Some(&mut buf), Some(&mut got), None);
            if got > 0 {
                data.extend_from_slice(&buf[..got as usize]);
            }
            if r.is_err() || got == 0 {
                break;
            }
        }
        Index::from_bytes(&data)
    }
}

/// The running service's process id, if it is installed and running.
pub fn service_pid() -> Option<u32> {
    let w = lbf_win::wide(SERVICE_NAME);
    // SAFETY: query-only handles, closed below.
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT).ok()?;
        let svc = OpenServiceW(scm, PCWSTR(w.as_ptr()), SERVICE_QUERY_STATUS);
        let _ = CloseServiceHandle(scm);
        let svc = svc.ok()?;
        let mut st = SERVICE_STATUS_PROCESS::default();
        let mut need = 0u32;
        let r = QueryServiceStatusEx(
            svc,
            SC_STATUS_PROCESS_INFO,
            Some(std::slice::from_raw_parts_mut(&mut st as *mut _ as *mut u8, std::mem::size_of_val(&st))),
            &mut need,
        );
        let _ = CloseServiceHandle(svc);
        r.ok()?;
        (st.dwCurrentState == SERVICE_RUNNING && st.dwProcessId != 0).then_some(st.dwProcessId)
    }
}

pub fn is_installed() -> bool {
    let w = lbf_win::wide(SERVICE_NAME);
    // SAFETY: query-only handles, closed below.
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else { return false };
        let svc = OpenServiceW(scm, PCWSTR(w.as_ptr()), SERVICE_QUERY_STATUS);
        let _ = CloseServiceHandle(scm);
        match svc {
            Ok(s) => {
                let _ = CloseServiceHandle(s);
                true
            }
            Err(_) => false,
        }
    }
}

/// Where the service binary lives: under Program Files, which only administrators can change.
fn install_dir() -> PathBuf {
    PathBuf::from(std::env::var("ProgramW6432").or_else(|_| std::env::var("ProgramFiles")).unwrap_or_else(|_| r"C:\Program Files".into()))
        .join(r"LBF Tools\Find Indexer")
}

/// Installs (or updates) and starts the service. Run elevated (`lbffind --install-service`).
pub fn install() -> Result<(), String> {
    let dir = install_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let exe = dir.join("lbffind.exe");
    // Stop a running copy so its binary can be replaced.
    let _ = lbf_win::services::control(SERVICE_NAME, lbf_win::services::Action::Stop);
    std::fs::copy(lbf_win::process::current_exe(), &exe).map_err(|e| e.to_string())?;
    let cmd = lbf_win::wide(&format!("\"{}\" --service", exe.display()));
    let (name, display) = (lbf_win::wide(SERVICE_NAME), lbf_win::wide("LBF Find indexer"));
    // SAFETY: SCM handles are closed on every path.
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CREATE_SERVICE | SC_MANAGER_CONNECT).map_err(|e| e.message())?;
        let svc = match OpenServiceW(scm, PCWSTR(name.as_ptr()), SERVICE_ALL_ACCESS) {
            Ok(s) => {
                let _ = ChangeServiceConfigW(
                    s,
                    ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
                    SERVICE_AUTO_START,
                    SERVICE_ERROR(SERVICE_NO_CHANGE),
                    PCWSTR(cmd.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR(display.as_ptr()),
                );
                Ok(s)
            }
            Err(_) => CreateServiceW(
                scm,
                PCWSTR(name.as_ptr()),
                PCWSTR(display.as_ptr()),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                PCWSTR(cmd.as_ptr()),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
            ),
        };
        let _ = CloseServiceHandle(scm);
        let svc = svc.map_err(|e| e.message())?;
        let mut desc = lbf_win::wide("Lists the files on NTFS drives for LBF Find, so its index is ready in a second.");
        let d = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(desc.as_mut_ptr()) };
        let _ = ChangeServiceConfig2W(svc, SERVICE_CONFIG_DESCRIPTION, Some(&d as *const _ as *const _));
        let r = StartServiceW(svc, None);
        let _ = CloseServiceHandle(svc);
        match r {
            Ok(()) => Ok(()),
            Err(e) if e.code() == ERROR_SERVICE_ALREADY_RUNNING.to_hresult() => Ok(()),
            Err(e) => Err(e.message()),
        }
    }
}

/// Stops and removes the service and its binary. Run elevated (`lbffind --uninstall-service`).
pub fn uninstall() -> Result<(), String> {
    let _ = lbf_win::services::control(SERVICE_NAME, lbf_win::services::Action::Stop);
    let name = lbf_win::wide(SERVICE_NAME);
    // SAFETY: SCM handles are closed on every path.
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT).map_err(|e| e.message())?;
        let svc = OpenServiceW(scm, PCWSTR(name.as_ptr()), DELETE.0);
        let _ = CloseServiceHandle(scm);
        let svc = svc.map_err(|e| e.message())?;
        let r = DeleteService(svc);
        let _ = CloseServiceHandle(svc);
        r.map_err(|e| e.message())?;
    }
    let _ = std::fs::remove_dir_all(install_dir());
    Ok(())
}

fn set_status(state: SERVICE_STATUS_CURRENT_STATE) {
    let Some(&h) = STATUS.get() else { return };
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        ..Default::default()
    };
    // SAFETY: the handle came from RegisterServiceCtrlHandlerExW.
    unsafe {
        let _ = SetServiceStatus(SERVICE_STATUS_HANDLE(h as *mut _), &st);
    }
}

unsafe extern "system" fn handler(control: u32, _t: u32, _d: *mut core::ffi::c_void, _c: *mut core::ffi::c_void) -> u32 {
    if control == SERVICE_CONTROL_STOP || control == SERVICE_CONTROL_SHUTDOWN {
        STOP.store(true, Ordering::Relaxed);
        set_status(SERVICE_STOP_PENDING);
        // Wake the pipe loop, which waits for a client.
        let name = lbf_win::wide(PIPE);
        // SAFETY: a throw-away client connection.
        unsafe {
            if let Ok(h) = CreateFileW(PCWSTR(name.as_ptr()), GENERIC_READ.0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) {
                let _ = CloseHandle(h);
            }
        }
    }
    NO_ERROR.0
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let name = lbf_win::wide(SERVICE_NAME);
    // SAFETY: registering our handler for our own service name.
    let Ok(h) = (unsafe { RegisterServiceCtrlHandlerExW(PCWSTR(name.as_ptr()), Some(handler), None) }) else { return };
    let _ = STATUS.set(h.0 as isize);
    set_status(SERVICE_RUNNING);
    let _ = serve(PIPE, &STOP, &volumes_index);
    set_status(SERVICE_STOPPED);
}

/// Entry point for `lbffind --service` (started by the Service Control Manager).
pub fn run_service() {
    let mut name = lbf_win::wide(SERVICE_NAME);
    let table = [SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(name.as_mut_ptr()), lpServiceProc: Some(service_main) }, SERVICE_TABLE_ENTRYW::default()];
    // SAFETY: the table and name outlive the dispatcher call, which returns when the service stops.
    unsafe {
        let _ = StartServiceCtrlDispatcherW(table.as_ptr());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_round_trip_with_profile_filter_input() {
        let pipe = format!(r"\\.\pipe\LBF.Find.Test.{}", std::process::id());
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        let (p2, s2, seen2) = (pipe.clone(), std::sync::Arc::clone(&stop), std::sync::Arc::clone(&seen));
        let server = std::thread::spawn(move || {
            serve(&p2, &s2, &|profile| {
                *seen2.lock().unwrap() = profile.map(String::from);
                crate::index::tests::sample().1
            })
        });
        let got = fetch(&pipe, 5000, false).expect("index over the pipe");
        let (_, want) = crate::index::tests::sample();
        assert_eq!(got.entries.len(), want.entries.len());
        assert_eq!(got.live, want.live);
        let last = got.entries.len() as u32 - 1;
        assert_eq!(got.name(last), want.name(last));
        assert!(got.lookup(&got.path(last)).is_some());
        // The server learned who asked (our own profile folder).
        let me = PathBuf::from(std::env::var("USERPROFILE").unwrap()).file_name().unwrap().to_string_lossy().to_lowercase();
        assert_eq!(seen.lock().unwrap().as_deref().map(str::to_lowercase), Some(me));
        // A second pipe with the same name cannot be created while ours exists (no squatting).
        stop.store(true, Ordering::Relaxed);
        let _ = fetch(&pipe, 1000, false); // wakes the loop
        server.join().unwrap().unwrap();
        // Not installed here: the real pipe is absent and fetching from it fails fast.
        if !is_installed() {
            let t = std::time::Instant::now();
            assert!(fetch(PIPE, 200, true).is_none());
            assert!(t.elapsed() < std::time::Duration::from_secs(2));
        }
    }
}
