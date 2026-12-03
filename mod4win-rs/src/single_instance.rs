//! Cross-platform Single-Instance guard & IPC file-handover for GUI mode (`win-x64`, `linux`, `retro-win32`).
//!
//! Headless CLI invocations (`--render-wav`, `--no-gui`, `--diff-suite`, `--help`, `--version`)
//! bypass this module completely so batch rendering and tests can run in parallel at any time.

use std::path::{Path, PathBuf};

/// Incoming command delivered from a second GUI launch to the primary running instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IpcCommand {
    Focus,
    OpenPath(PathBuf),
}

/// Result of checking whether another MOD4WIN GUI instance is already running for the current user.
pub enum SingleInstanceOutcome {
    Primary(SingleInstanceGuard),
    SecondaryForwarded,
}

/// Resolves a CLI file argument against the launching process's current working directory
/// before forwarding it over IPC to the already-running instance.
pub fn resolve_cli_arg_for_ipc(raw_arg: &str) -> PathBuf {
    let trimmed = raw_arg.trim();
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    if let Ok(canon) = std::fs::canonicalize(p) {
        return canon;
    }
    if let Ok(cwd) = std::env::current_dir() {
        return cwd.join(p);
    }
    p.to_path_buf()
}

// =============================================================================
// UNIX / LINUX IMPLEMENTATION (100% Safe Rust, UnixListener in XDG_RUNTIME_DIR)
// =============================================================================

#[cfg(unix)]
mod imp {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::time::Duration;

    use super::{IpcCommand, SingleInstanceOutcome, resolve_cli_arg_for_ipc};

    fn socket_path() -> PathBuf {
        if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR")
            && !xdg.trim().is_empty()
        {
            return PathBuf::from(xdg.trim()).join("mod4win-gui.sock");
        }
        let uid_tag = std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("Uid:"))
                    .and_then(|l| l.split_whitespace().nth(1))
                    .map(str::to_owned)
            })
            .or_else(|| std::env::var("USER").ok())
            .unwrap_or_else(|| "default".to_string());
        std::env::temp_dir().join(format!("mod4win-gui-{uid_tag}.sock"))
    }

    pub struct SingleInstanceGuard {
        listener: Option<UnixListener>,
        sock_path: PathBuf,
    }

    impl SingleInstanceGuard {
        #[cfg(test)]
        pub(super) fn from_test_socket(listener: UnixListener, sock_path: PathBuf) -> Self {
            Self {
                listener: Some(listener),
                sock_path,
            }
        }

        pub fn poll(&self, out: &mut Vec<IpcCommand>) {
            let Some(ref listener) = self.listener else {
                return;
            };
            for _ in 0..8 {
                let Ok((stream, _)) = listener.accept() else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
                let reader = BufReader::new(stream);
                for line in reader.lines().take(4).flatten() {
                    if let Some(rest) = line.strip_prefix("OPEN\t") {
                        let trimmed = rest.trim();
                        if !trimmed.is_empty() {
                            out.push(IpcCommand::OpenPath(PathBuf::from(trimmed)));
                        } else {
                            out.push(IpcCommand::Focus);
                        }
                    } else if line.trim() == "FOCUS" {
                        out.push(IpcCommand::Focus);
                    }
                }
            }
        }
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            drop(self.listener.take());
            if !self.sock_path.as_os_str().is_empty() {
                let _ = std::fs::remove_file(&self.sock_path);
            }
        }
    }

    pub fn try_acquire_or_forward(file_arg: Option<&str>) -> SingleInstanceOutcome {
        let sock_path = socket_path();

        if let Ok(mut stream) = UnixStream::connect(&sock_path) {
            let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));
            let msg = if let Some(arg) = file_arg.filter(|s| !s.trim().is_empty()) {
                let resolved = resolve_cli_arg_for_ipc(arg);
                format!("OPEN\t{}\n", resolved.to_string_lossy())
            } else {
                "FOCUS\n".to_string()
            };
            if stream.write_all(msg.as_bytes()).is_ok() {
                let _ = stream.flush();
                return SingleInstanceOutcome::SecondaryForwarded;
            }
        }

        let _ = std::fs::remove_file(&sock_path);
        match UnixListener::bind(&sock_path) {
            Ok(listener) => {
                let _ = listener.set_nonblocking(true);
                SingleInstanceOutcome::Primary(SingleInstanceGuard {
                    listener: Some(listener),
                    sock_path,
                })
            }
            Err(_) => SingleInstanceOutcome::Primary(SingleInstanceGuard {
                listener: None,
                sock_path: PathBuf::new(),
            }),
        }
    }
}

// =============================================================================
// MODERN WINDOWS IMPLEMENTATION (Named Mutex + Hidden WM_COPYDATA Window)
// =============================================================================

#[cfg(all(target_os = "windows", not(feature = "retro-win32")))]
mod imp {
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    use super::{IpcCommand, SingleInstanceOutcome, resolve_cli_arg_for_ipc};

    type HANDLE = *mut c_void;
    type HWND = isize;
    type HINSTANCE = isize;
    type UINT = u32;
    type DWORD = u32;
    type BOOL = i32;
    type WPARAM = usize;
    type LPARAM = isize;
    type LRESULT = isize;

    const ERROR_ALREADY_EXISTS: DWORD = 183;
    const WM_DESTROY: UINT = 0x0002;
    const WM_CLOSE: UINT = 0x0010;
    const WM_COPYDATA: UINT = 0x004A;
    const SMTO_ABORTIFHUNG: UINT = 0x0002;
    const COPYDATA_MAGIC: usize = 0x4D34_5731; // "M4W1"

    #[repr(C)]
    struct CopyDataStruct {
        dw_data: usize,
        cb_data: DWORD,
        lp_data: *const c_void,
    }

    #[repr(C)]
    struct WndClassW {
        style: UINT,
        lpfn_wnd_proc: unsafe extern "system" fn(HWND, UINT, WPARAM, LPARAM) -> LRESULT,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: HINSTANCE,
        h_icon: isize,
        h_cursor: isize,
        h_br_background: isize,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
    }

    #[repr(C)]
    struct Msg {
        hwnd: HWND,
        message: UINT,
        w_param: WPARAM,
        l_param: LPARAM,
        time: DWORD,
        pt_x: i32,
        pt_y: i32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(attrs: *mut c_void, initial_owner: BOOL, name: *const u16) -> HANDLE;
        fn CloseHandle(h: HANDLE) -> BOOL;
        fn GetLastError() -> DWORD;
        fn GetModuleHandleW(name: *const u16) -> HINSTANCE;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassW(wc: *const WndClassW) -> u16;
        fn CreateWindowExW(
            ex_style: DWORD,
            class_name: *const u16,
            window_name: *const u16,
            style: DWORD,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            parent: HWND,
            menu: isize,
            instance: HINSTANCE,
            param: *mut c_void,
        ) -> HWND;
        fn DefWindowProcW(hwnd: HWND, msg: UINT, w_param: WPARAM, l_param: LPARAM) -> LRESULT;
        fn GetMessageW(msg: *mut Msg, hwnd: HWND, min: UINT, max: UINT) -> BOOL;
        fn TranslateMessage(msg: *const Msg) -> BOOL;
        fn DispatchMessageW(msg: *const Msg) -> LRESULT;
        fn PostQuitMessage(code: i32);
        fn PostMessageW(hwnd: HWND, msg: UINT, w_param: WPARAM, l_param: LPARAM) -> BOOL;
        fn DestroyWindow(hwnd: HWND) -> BOOL;
        fn FindWindowW(class_name: *const u16, window_name: *const u16) -> HWND;
        fn GetWindowThreadProcessId(hwnd: HWND, process_id: *mut DWORD) -> DWORD;
        fn AllowSetForegroundWindow(process_id: DWORD) -> BOOL;
        fn SendMessageTimeoutW(
            hwnd: HWND,
            msg: UINT,
            w_param: WPARAM,
            l_param: LPARAM,
            flags: UINT,
            timeout: UINT,
            result: *mut usize,
        ) -> LRESULT;
    }

    static IPC_QUEUE: OnceLock<Arc<Mutex<VecDeque<IpcCommand>>>> = OnceLock::new();

    fn shared_queue() -> &'static Arc<Mutex<VecDeque<IpcCommand>>> {
        IPC_QUEUE.get_or_init(|| Arc::new(Mutex::new(VecDeque::with_capacity(8))))
    }

    fn wide_z(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe extern "system" fn ipc_wnd_proc(
        hwnd: HWND,
        msg: UINT,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_COPYDATA => {
                if l_param != 0 {
                    let cds = unsafe { &*(l_param as *const CopyDataStruct) };
                    if cds.dw_data == COPYDATA_MAGIC {
                        let cmd = if cds.cb_data > 0 && !cds.lp_data.is_null() {
                            let len = (cds.cb_data as usize).min(16_384);
                            let bytes =
                                unsafe { std::slice::from_raw_parts(cds.lp_data as *const u8, len) };
                            let s = String::from_utf8_lossy(bytes).trim().to_string();
                            if s.is_empty() {
                                IpcCommand::Focus
                            } else {
                                IpcCommand::OpenPath(PathBuf::from(s))
                            }
                        } else {
                            IpcCommand::Focus
                        };
                        if let Ok(mut q) = shared_queue().lock() {
                            q.push_back(cmd);
                        }
                        return 1;
                    }
                }
                0
            }
            WM_CLOSE => {
                unsafe {
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                unsafe {
                    PostQuitMessage(0);
                }
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) },
        }
    }

    pub struct SingleInstanceGuard {
        mutex_raw: usize,
        ipc_hwnd: Arc<AtomicIsize>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl SingleInstanceGuard {
        pub fn poll(&self, out: &mut Vec<IpcCommand>) {
            if let Ok(mut q) = shared_queue().lock() {
                while let Some(cmd) = q.pop_front() {
                    out.push(cmd);
                }
            }
        }
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            let hwnd = self.ipc_hwnd.swap(0, Ordering::SeqCst);
            if hwnd != 0 {
                unsafe {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
            }
            if let Some(th) = self.thread.take() {
                let _ = th.join();
            }
            if self.mutex_raw != 0 {
                unsafe {
                    CloseHandle(self.mutex_raw as HANDLE);
                }
            }
        }
    }

    pub fn try_acquire_or_forward(file_arg: Option<&str>) -> SingleInstanceOutcome {
        let mutex_name = wide_z("Local\\MOD4WIN_SingleInstance_v3");
        let class_name = wide_z("MOD4WIN_IPC_MSGWND");

        let mutex_handle = unsafe { CreateMutexW(null_mut(), 0, mutex_name.as_ptr()) };
        if mutex_handle.is_null() {
            return SingleInstanceOutcome::Primary(SingleInstanceGuard {
                mutex_raw: 0,
                ipc_hwnd: Arc::new(AtomicIsize::new(0)),
                thread: None,
            });
        }

        let already_exists = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
        if already_exists {
            let payload: Vec<u8> = if let Some(arg) = file_arg.filter(|s| !s.trim().is_empty()) {
                resolve_cli_arg_for_ipc(arg)
                    .to_string_lossy()
                    .into_owned()
                    .into_bytes()
            } else {
                Vec::new()
            };

            for _ in 0..12 {
                let target_hwnd = unsafe { FindWindowW(class_name.as_ptr(), null()) };
                if target_hwnd != 0 {
                    unsafe {
                        let mut pid: DWORD = 0;
                        GetWindowThreadProcessId(target_hwnd, &mut pid);
                        if pid != 0 {
                            AllowSetForegroundWindow(pid);
                        }
                        let cds = CopyDataStruct {
                            dw_data: COPYDATA_MAGIC,
                            cb_data: payload.len() as DWORD,
                            lp_data: if payload.is_empty() {
                                null()
                            } else {
                                payload.as_ptr() as *const c_void
                            },
                        };
                        let mut res: usize = 0;
                        let ok = SendMessageTimeoutW(
                            target_hwnd,
                            WM_COPYDATA,
                            0,
                            (&cds as *const CopyDataStruct) as LPARAM,
                            SMTO_ABORTIFHUNG,
                            1500,
                            &mut res,
                        );
                        CloseHandle(mutex_handle);
                        if ok != 0 {
                            return SingleInstanceOutcome::SecondaryForwarded;
                        }
                    }
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            unsafe {
                CloseHandle(mutex_handle);
            }
            return SingleInstanceOutcome::SecondaryForwarded;
        }

        let _ = shared_queue();
        let ipc_hwnd = Arc::new(AtomicIsize::new(0));
        let ipc_hwnd_clone = Arc::clone(&ipc_hwnd);
        let thread = std::thread::Builder::new()
            .name("mod4win-ipc".into())
            .spawn(move || unsafe {
                let hinst = GetModuleHandleW(null());
                let cls = wide_z("MOD4WIN_IPC_MSGWND");
                let title = wide_z("MOD4WIN IPC");
                let wc = WndClassW {
                    style: 0,
                    lpfn_wnd_proc: ipc_wnd_proc,
                    cb_cls_extra: 0,
                    cb_wnd_extra: 0,
                    h_instance: hinst,
                    h_icon: 0,
                    h_cursor: 0,
                    h_br_background: 0,
                    lpsz_menu_name: null(),
                    lpsz_class_name: cls.as_ptr(),
                };
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(
                    0,
                    cls.as_ptr(),
                    title.as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    hinst,
                    null_mut(),
                );
                if hwnd == 0 {
                    return;
                }
                ipc_hwnd_clone.store(hwnd, Ordering::SeqCst);
                let mut msg: Msg = std::mem::zeroed();
                while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            })
            .ok();

        SingleInstanceOutcome::Primary(SingleInstanceGuard {
            mutex_raw: mutex_handle as usize,
            ipc_hwnd,
            thread,
        })
    }
}

// =============================================================================
// RETRO WIN32S IMPLEMENTATION (Windows 3.11 Win32s 1.30c / Windows 95 / NT 3.51)
// =============================================================================

#[cfg(feature = "retro-win32")]
mod imp {
    use super::{IpcCommand, SingleInstanceOutcome, resolve_cli_arg_for_ipc};

    pub struct SingleInstanceGuard;

    impl SingleInstanceGuard {
        #[inline]
        pub fn poll(&self, _out: &mut Vec<IpcCommand>) {}
    }

    pub fn try_acquire_or_forward(file_arg: Option<&str>) -> SingleInstanceOutcome {
        let resolved = file_arg
            .filter(|s| !s.trim().is_empty())
            .map(|a| resolve_cli_arg_for_ipc(a).to_string_lossy().into_owned());
        if crate::ui::retro_host::try_forward_to_existing_retro_instance(resolved.as_deref()) {
            SingleInstanceOutcome::SecondaryForwarded
        } else {
            SingleInstanceOutcome::Primary(SingleInstanceGuard)
        }
    }
}

pub use imp::{SingleInstanceGuard, try_acquire_or_forward};

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn test_unix_single_instance_focus_and_open_handover() {
        let tmp = std::env::temp_dir().join(format!(
            "m4w-ipc-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let sock = tmp.join("test.sock");

        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        listener.set_nonblocking(true).unwrap();

        // Simulate secondary launch sending FOCUS + OPEN
        {
            use std::io::Write;
            let mut s1 = std::os::unix::net::UnixStream::connect(&sock).unwrap();
            s1.write_all(b"FOCUS\n").unwrap();
            let mut s2 = std::os::unix::net::UnixStream::connect(&sock).unwrap();
            s2.write_all(b"OPEN\t/tmp/AXEL_F.MOD\n").unwrap();
        }

        let guard = imp::SingleInstanceGuard::from_test_socket(listener, sock.clone());
        let mut cmds = Vec::new();
        guard.poll(&mut cmds);
        assert_eq!(
            cmds,
            vec![
                IpcCommand::Focus,
                IpcCommand::OpenPath(PathBuf::from("/tmp/AXEL_F.MOD")),
            ]
        );
        drop(guard);
        assert!(!sock.exists(), "Guard Drop must unlink socket");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
