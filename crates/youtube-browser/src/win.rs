use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

fn is_dir_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".write_probe.{}", std::process::id()));
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// アプリのデータ保存ディレクトリを解決する（ポータブル優先：exe の隣に書き込めない場合のみ LocalAppData）
pub fn app_data_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            // target/debug や target/release から実行している開発時はプロジェクトルートを使う
            let candidate = if dir.ends_with("debug") || dir.ends_with("release") {
                dir.parent()
                    .and_then(|p| p.parent())
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| dir.to_path_buf())
            } else {
                dir.to_path_buf()
            };
            let data_dir = candidate.join("data");
            if is_dir_writable(&data_dir) {
                return data_dir;
            }
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("YoutubeHub");
        let _ = std::fs::create_dir_all(&p);
        return p;
    }
    PathBuf::from("data")
}

/// exe の隣 / bin / 開発ビルドのプロジェクトルートから外部ツールや DLL を探す（CWD / PATH は参照しない）
pub fn find_companion_file(names: &[&str]) -> Option<PathBuf> {
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            search_dirs.push(dir.to_path_buf());
            search_dirs.push(dir.join("bin"));
            if dir.ends_with("deps") {
                if let Some(root) = dir.parent().and_then(|p| p.parent()).and_then(|p| p.parent())
                {
                    search_dirs.push(root.to_path_buf());
                    search_dirs.push(root.join("bin"));
                }
            } else if dir.ends_with("debug") || dir.ends_with("release") {
                if let Some(root) = dir.parent().and_then(|p| p.parent()) {
                    search_dirs.push(root.to_path_buf());
                    search_dirs.push(root.join("bin"));
                }
            }
        }
    }

    for dir in &search_dirs {
        for name in names {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub enum IpcCommand {
    Focus,
    OpenInput(String),
}

pub fn parse_cli_args(args: &[String]) -> Option<IpcCommand> {
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--open-video" | "--open-channel" | "--open-playlist" | "--open" => {
                if let Some(val) = iter.next() {
                    return Some(IpcCommand::OpenInput(val.clone()));
                }
            }
            other if !other.starts_with('-') => {
                return Some(IpcCommand::OpenInput(other.to_string()));
            }
            _ => {}
        }
    }
    None
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::RawHandle;
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, HWND,
        LPARAM,
    };
    use windows::Win32::Security::{
        ACL, ACL_REVISION, AddAccessAllowedAce, GetLengthSid, GetTokenInformation,
        InitializeAcl, InitializeSecurityDescriptor, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_INBOUND,
    };
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput,
    };
    use windows::Win32::System::Power::{
        ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };
    use windows::Win32::System::Threading::{
        CreateMutexW, GetCurrentProcess, GetCurrentProcessId, OpenProcessToken,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic,
        IsWindowVisible, MB_ICONERROR, MB_OK, MessageBoxW, SW_RESTORE, SWP_NOMOVE, SWP_NOSIZE,
        SetForegroundWindow, SetWindowPos, ShowWindow,
    };
    use windows::core::{BOOL, PCWSTR};

    const PIPE_NAME: &str = r"\\.\pipe\YoutubeHub_SingleInstance_IPC_v1";
    const MUTEX_NAME: &str = "Local\\YoutubeHub_SingleInstance_Mutex_v1";
    const MAX_IPC_BYTES: usize = 16 * 1024;

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    struct OwnerPipeSecurity {
        _token_buf: Vec<u8>,
        _acl_buf: Vec<u8>,
        sd: SECURITY_DESCRIPTOR,
    }

    impl OwnerPipeSecurity {
        fn new_current_user() -> Option<Self> {
            unsafe {
                let mut token = HANDLE::default();
                OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
                let mut needed = 0u32;
                let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
                if needed == 0 {
                    let _ = CloseHandle(token);
                    return None;
                }
                let mut token_buf = vec![0u8; needed as usize];
                if GetTokenInformation(
                    token,
                    TokenUser,
                    Some(token_buf.as_mut_ptr() as *mut _),
                    needed,
                    &mut needed,
                )
                .is_err()
                {
                    let _ = CloseHandle(token);
                    return None;
                }
                let _ = CloseHandle(token);

                let user_sid = (*(token_buf.as_ptr() as *const TOKEN_USER)).User.Sid;
                let sid_len = GetLengthSid(user_sid) as usize;
                let acl_len = std::mem::size_of::<ACL>() + 8 + sid_len + 16;
                let mut acl_buf = vec![0u8; acl_len];
                let acl_ptr = acl_buf.as_mut_ptr() as *mut ACL;
                InitializeAcl(acl_ptr, acl_len as u32, ACL_REVISION).ok()?;
                // GENERIC_ALL (0x10000000) for current user only
                AddAccessAllowedAce(acl_ptr, ACL_REVISION, 0x1000_0000, user_sid).ok()?;

                let mut sd = SECURITY_DESCRIPTOR::default();
                let psd = PSECURITY_DESCRIPTOR(&mut sd as *mut _ as *mut _);
                InitializeSecurityDescriptor(psd, 1).ok()?;
                SetSecurityDescriptorDacl(psd, true, Some(acl_ptr), false).ok()?;
                Some(Self {
                    _token_buf: token_buf,
                    _acl_buf: acl_buf,
                    sd,
                })
            }
        }

        fn as_attributes(&mut self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: &mut self.sd as *mut _ as *mut _,
                bInheritHandle: BOOL(0),
            }
        }
    }

    pub struct SingleInstanceGuard {
        _handle: HANDLE,
    }
    unsafe impl Send for SingleInstanceGuard {}
    unsafe impl Sync for SingleInstanceGuard {}

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self._handle);
            }
        }
    }

    pub fn try_acquire_single_instance() -> Option<SingleInstanceGuard> {
        let name = to_wide(MUTEX_NAME);
        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr())).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(SingleInstanceGuard { _handle: handle })
        }
    }

    pub fn send_to_existing_instance(cmd: &IpcCommand) -> bool {
        let payload = match cmd {
            IpcCommand::Focus => "FOCUS\n".to_string(),
            IpcCommand::OpenInput(s) => {
                let clean: String = s
                    .chars()
                    .filter(|c| !matches!(c, '\r' | '\n' | '\0'))
                    .collect();
                format!("OPEN:{clean}\n")
            }
        };
        let wide = to_wide(PIPE_NAME);
        for _ in 0..40 {
            unsafe {
                if let Ok(handle) = CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    FILE_GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                ) {
                    let mut file: File = std::os::windows::io::FromRawHandle::from_raw_handle(
                        handle.0 as RawHandle,
                    );
                    let ok = file.write_all(payload.as_bytes()).is_ok();
                    return ok;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        false
    }

    /// 二重起動の受け口になるパイプを作る。使えるのは今のユーザーだけ。
    fn create_ipc_pipe(name: &[u16]) -> HANDLE {
        let mut sec = OwnerPipeSecurity::new_current_user();
        // Windows へはポインターで渡すので、呼び出しが終わるまで変数に持つ
        let mut attributes = sec.as_mut().map(|s| s.as_attributes());
        let attributes_ptr = attributes
            .as_mut()
            .map(|a| a as *mut SECURITY_ATTRIBUTES as *const SECURITY_ATTRIBUTES);
        unsafe {
            CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                PIPE_ACCESS_INBOUND,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                8,
                4096,
                4096,
                0,
                attributes_ptr,
            )
        }
    }

    pub fn start_ipc_server(tx: Sender<IpcCommand>, ctx: egui::Context) {
        std::thread::spawn(move || {
            let wide = to_wide(PIPE_NAME);
            loop {
                unsafe {
                    let pipe = create_ipc_pipe(&wide);
                    if pipe.is_invalid() {
                        std::thread::sleep(std::time::Duration::from_millis(250));
                        continue;
                    }
                    let connected = match ConnectNamedPipe(pipe, None) {
                        Ok(()) => true,
                        Err(e) => e.code() == ERROR_PIPE_CONNECTED.into(),
                    };
                    if !connected {
                        let _ = CloseHandle(pipe);
                        continue;
                    }

                    let tx_c = tx.clone();
                    let ctx_c = ctx.clone();
                    let raw_handle = pipe.0 as usize;
                    std::thread::spawn(move || {
                        let pipe = HANDLE(raw_handle as *mut _);
                        let mut buf = [0u8; 4096];
                        let mut read_bytes = 0u32;
                        let mut raw_bytes = Vec::new();
                        loop {
                            let ok = windows::Win32::Storage::FileSystem::ReadFile(
                                pipe,
                                Some(&mut buf),
                                Some(&mut read_bytes),
                                None,
                            );
                            if ok.is_err() || read_bytes == 0 {
                                break;
                            }
                            let take = (read_bytes as usize)
                                .min(MAX_IPC_BYTES.saturating_sub(raw_bytes.len()));
                            raw_bytes.extend_from_slice(&buf[..take]);
                            if raw_bytes.len() >= MAX_IPC_BYTES {
                                break;
                            }
                        }
                        let _ = DisconnectNamedPipe(pipe);
                        let _ = CloseHandle(pipe);

                        let raw_msg = String::from_utf8_lossy(&raw_bytes);
                        for line in raw_msg.lines() {
                            let line = line.trim();
                            if line == "FOCUS" {
                                let _ = tx_c.send(IpcCommand::Focus);
                                ctx_c.request_repaint();
                            } else if let Some(rest) = line.strip_prefix("OPEN:") {
                                let _ = tx_c.send(IpcCommand::OpenInput(rest.to_string()));
                                ctx_c.request_repaint();
                            }
                        }
                    });
                }
            }
        });
    }

    pub fn bring_current_process_to_front() {
        unsafe {
            let pid = GetCurrentProcessId();
            unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
                let target_pid = lparam.0 as u32;
                let mut win_pid = 0u32;
                unsafe {
                    GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
                    if win_pid == target_pid && IsWindowVisible(hwnd).as_bool() {
                        if IsIconic(hwnd).as_bool() {
                            let _ = ShowWindow(hwnd, SW_RESTORE);
                        }
                        let _ = SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE,
                        );
                        let _ = SetWindowPos(
                            hwnd,
                            Some(HWND_NOTOPMOST),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE,
                        );
                        let _ = SetForegroundWindow(hwnd);
                        return BOOL(0);
                    }
                }
                BOOL(1)
            }
            let _ = EnumWindows(Some(enum_proc), LPARAM(pid as isize));
        }
    }

    pub struct ChildJobObject {
        handle: HANDLE,
    }
    unsafe impl Send for ChildJobObject {}
    unsafe impl Sync for ChildJobObject {}

    impl ChildJobObject {
        pub fn new() -> Option<Self> {
            unsafe {
                let job = CreateJobObjectW(None, None).ok()?;
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
                .ok()?;
                Some(Self { handle: job })
            }
        }

        pub fn assign_child(&self, child: &std::process::Child) {
            use std::os::windows::io::AsRawHandle;
            unsafe {
                let _ = AssignProcessToJobObject(self.handle, HANDLE(child.as_raw_handle() as _));
            }
        }
    }

    impl Drop for ChildJobObject {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }

    pub struct SleepInhibitor {
        active: bool,
        last_refresh: Option<std::time::Instant>,
        /// 画面とシステムを起こしておく指定の切り替え。テストでは偽物にする。
        keep_awake: fn(bool),
        /// 無操作の時間を数え直す。
        reset_idle: fn(),
    }

    impl SleepInhibitor {
        pub fn new() -> Self {
            Self {
                active: false,
                last_refresh: None,
                keep_awake: set_execution_state,
                reset_idle: reset_idle_timer,
            }
        }

        pub fn set_active(&mut self, active: bool) {
            if active {
                let need_refresh = !self.active
                    || self
                        .last_refresh
                        .map(|t| t.elapsed() >= std::time::Duration::from_secs(30))
                        .unwrap_or(true);
                if need_refresh {
                    (self.keep_awake)(true);
                    // 上の指定ではスクリーンセーバーは止まらないので、無操作の時間も数え直す
                    (self.reset_idle)();
                    self.active = true;
                    self.last_refresh = Some(std::time::Instant::now());
                }
            } else if self.active {
                (self.keep_awake)(false);
                self.active = false;
                self.last_refresh = None;
            }
        }
    }

    fn set_execution_state(on: bool) {
        let state = if on {
            ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        unsafe {
            let _ = SetThreadExecutionState(state);
        }
    }

    /// 移動量 0 のマウス入力を送る。カーソルは動かない。
    fn reset_idle_timer() {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT { dwFlags: MOUSEEVENTF_MOVE, ..Default::default() },
            },
        };
        unsafe {
            let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    impl Drop for SleepInhibitor {
        fn drop(&mut self) {
            self.set_active(false);
        }
    }

    pub fn show_error_dialog(title: &str, message: &str) {
        let title_w = to_wide(title);
        let msg_w = to_wide(message);
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(msg_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                MB_OK | MB_ICONERROR,
            );
        }
    }

    // Silence unused import warning for FILE_GENERIC_READ if unused
    #[allow(dead_code)]
    fn _keep_imports() {
        let _ = FILE_GENERIC_READ;
    }

    #[cfg(test)]
    mod pipe_tests {
        use super::*;
        use windows::Win32::Security::{
            DACL_SECURITY_INFORMATION, GetKernelObjectSecurity, GetSecurityDescriptorDacl,
        };

        #[test]
        fn ipc_pipe_is_open_to_the_current_user_only() {
            let name = to_wide(&format!(r"\\.\pipe\YoutubeHub_test_{}", std::process::id()));
            let pipe = create_ipc_pipe(&name);
            assert!(!pipe.is_invalid());
            let mut buf = [0u64; 128];
            let mut needed = 0u32;
            let sd = PSECURITY_DESCRIPTOR(buf.as_mut_ptr().cast());
            let mut present = BOOL(0);
            let mut defaulted = BOOL(0);
            let mut dacl: *mut ACL = std::ptr::null_mut();
            unsafe {
                GetKernelObjectSecurity(
                    pipe,
                    DACL_SECURITY_INFORMATION.0,
                    Some(sd),
                    std::mem::size_of_val(&buf) as u32,
                    &mut needed,
                )
                .unwrap();
                GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted).unwrap();
                assert!(present.as_bool() && !dacl.is_null());
                // 既定の権限（管理者や全員の読み取りなどで複数件）ではなく、指定した1件だけ
                assert_eq!((*dacl).AceCount, 1);
                let _ = CloseHandle(pipe);
            }
        }
    }

    #[cfg(test)]
    mod sleep_tests {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering};

        static NUDGES: AtomicUsize = AtomicUsize::new(0);

        #[test]
        fn playing_video_keeps_resetting_the_idle_timer() {
            let mut s = SleepInhibitor::new();
            s.keep_awake = |_| {};
            s.reset_idle = || {
                NUDGES.fetch_add(1, Ordering::SeqCst);
            };
            s.set_active(true);
            s.set_active(true);
            assert_eq!(NUDGES.load(Ordering::SeqCst), 1);
            // 30秒たったら、もう一度数え直す
            s.last_refresh = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(31));
            s.set_active(true);
            assert_eq!(NUDGES.load(Ordering::SeqCst), 2);
            s.set_active(false);
            assert_eq!(NUDGES.load(Ordering::SeqCst), 2);
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    pub struct SingleInstanceGuard;
    pub struct ChildJobObject;
    impl ChildJobObject {
        pub fn new() -> Option<Self> {
            Some(Self)
        }
        pub fn assign_child(&self, _child: &std::process::Child) {}
    }
    pub struct SleepInhibitor;
    impl SleepInhibitor {
        pub fn new() -> Self {
            Self
        }
        pub fn set_active(&mut self, _active: bool) {}
    }
    pub fn try_acquire_single_instance() -> Option<SingleInstanceGuard> {
        Some(SingleInstanceGuard)
    }
    pub fn send_to_existing_instance(_cmd: &IpcCommand) -> bool {
        false
    }
    pub fn start_ipc_server(_tx: Sender<IpcCommand>, _ctx: egui::Context) {}
    pub fn bring_current_process_to_front() {}
    pub fn show_error_dialog(title: &str, message: &str) {
        eprintln!("{title}: {message}");
    }
}

#[allow(unused_imports)]
pub use platform::{
    ChildJobObject, SingleInstanceGuard, SleepInhibitor, bring_current_process_to_front,
    send_to_existing_instance, show_error_dialog, start_ipc_server, try_acquire_single_instance,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

impl Default for WindowBounds {
    fn default() -> Self {
        Self {
            x: 80.0,
            y: 60.0,
            width: 1360.0,
            height: 860.0,
            maximized: false,
        }
    }
}

pub fn load_window_bounds(data_dir: &Path) -> WindowBounds {
    let path = data_dir.join("window.ini");
    let Ok(mut f) = File::open(path) else {
        return WindowBounds::default();
    };
    let mut text = String::new();
    if f.read_to_string(&mut text).is_err() {
        return WindowBounds::default();
    }
    let mut b = WindowBounds::default();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val_str = v.trim();
            if key == "maximized" {
                b.maximized = matches!(val_str, "1" | "true" | "TRUE" | "yes");
                continue;
            }
            if let Ok(val) = val_str.parse::<f32>() {
                if !val.is_finite() {
                    continue;
                }
                match key {
                    "x" if val > -10000.0 && val < 20000.0 => b.x = val,
                    "y" if val > -10000.0 && val < 20000.0 => b.y = val,
                    "width" if val >= 640.0 => b.width = val,
                    "height" if val >= 480.0 => b.height = val,
                    _ => {}
                }
            }
        }
    }
    b
}

pub fn save_window_bounds(data_dir: &Path, bounds: WindowBounds) {
    let path = data_dir.join("window.ini");
    let tmp = data_dir.join(format!("window.ini.tmp.{}", std::process::id()));
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&tmp)
    {
        let ok = writeln!(f, "x={:.0}", bounds.x).is_ok()
            && writeln!(f, "y={:.0}", bounds.y).is_ok()
            && writeln!(f, "width={:.0}", bounds.width).is_ok()
            && writeln!(f, "height={:.0}", bounds.height).is_ok()
            && writeln!(f, "maximized={}", bounds.maximized).is_ok()
            && f.sync_all().is_ok();
        drop(f);
        if ok {
            if std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_bounds_round_trip_and_minimized_guard() {
        let dir = tempfile::tempdir().unwrap();
        let saved = WindowBounds {
            x: 120.0,
            y: 90.0,
            width: 1440.0,
            height: 900.0,
            maximized: true,
        };
        save_window_bounds(dir.path(), saved);
        let loaded = load_window_bounds(dir.path());
        assert_eq!(loaded, saved);

        // Guard against legacy minimized (-32000) coordinates
        std::fs::write(
            dir.path().join("window.ini"),
            "x=-32000\ny=-32000\nwidth=1280\nheight=720\nmaximized=false\n",
        )
        .unwrap();
        let guarded = load_window_bounds(dir.path());
        assert_eq!(guarded.x, WindowBounds::default().x);
        assert_eq!(guarded.y, WindowBounds::default().y);
        assert_eq!(guarded.width, 1280.0);
        assert_eq!(guarded.height, 720.0);
        assert!(!guarded.maximized);
    }
}
