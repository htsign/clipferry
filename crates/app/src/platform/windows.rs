use super::{RawClip, SetClip};
use crate::app::App;
use crate::dib;
use clipferry_core::engine::lock;
use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

pub const FONTS: &[&str] = &[
    r"C:\Windows\Fonts\YuGothM.ttc",
    r"C:\Windows\Fonts\meiryo.ttc",
    r"C:\Windows\Fonts\msgothic.ttc",
];

pub const EMOJI_FONTS: &[&str] = &[r"C:\Windows\Fonts\seguiemj.ttf"];

const CLASS: PCWSTR = w!("clipferry.shell");
const WM_TRAY: u32 = WM_APP + 1;
const WM_SET_CLIP: u32 = WM_APP + 2;
const WM_OPEN: u32 = WM_APP + 3;
const WM_HOTKEY_CHANGED: u32 = WM_APP + 4;
const WM_TOOLTIP: u32 = WM_APP + 5;
const WM_NOTICE: u32 = WM_APP + 6;
const WM_STOP: u32 = WM_APP + 7;

const TIMER_READ: usize = 1;
const TIMER_SET: usize = 2;
const HOTKEY_ID: i32 = 1;
const TRAY_ID: u32 = 1;
const MENU_OPEN: usize = 10;
const MENU_PAUSE: usize = 11;
const MENU_QUIT: usize = 12;

static HWND_SHELL: AtomicIsize = AtomicIsize::new(0);
static PEERS: AtomicUsize = AtomicUsize::new(usize::MAX);
static APP: OnceLock<Arc<App>> = OnceLock::new();
static PENDING: Mutex<VecDeque<SetClip>> = Mutex::new(VecDeque::new());
static NOTICES: Mutex<VecDeque<(String, String)>> = Mutex::new(VecDeque::new());

thread_local! {
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static READ_TRIES: Cell<u32> = const { Cell::new(0) };
    static SET_TRIES: Cell<u32> = const { Cell::new(0) };
}

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

fn err(e: windows::core::Error) -> io::Error {
    io::Error::other(e.message())
}

fn shell() -> Option<HWND> {
    let h = HWND_SHELL.load(Ordering::Acquire);
    (h != 0).then_some(HWND(h as *mut _))
}

fn post(msg: u32) {
    if let Some(h) = shell() {
        // SAFETY: 引数にポインターを含まない。ウィンドウが消えていれば失敗するだけ
        let _ = unsafe { PostMessageW(Some(h), msg, WPARAM(0), LPARAM(0)) };
    }
}

// ---- 暗号化保存 ---------------------------------------------------------

/// 設定の秘密を守る手段。DPAPI は鍵を持たずに使える
pub struct Vault;

impl Vault {
    /// 値を暗号化する。DPAPI では項目名 `field` を使わない
    pub fn seal(&self, _field: &str, plain: &[u8]) -> io::Result<Vec<u8>> {
        dpapi(plain, true)
    }

    /// 値を復号する。復号できなければ None。DPAPI では項目名 `field` を使わない
    pub fn open(&self, _field: &str, sealed: &[u8]) -> Option<Vec<u8>> {
        dpapi(sealed, false).ok()
    }

    /// 設定ファイルに書く、秘密の守り方の記録。DPAPI は記録が要らない
    pub fn protection(&self) -> Option<serde_json::Value> {
        None
    }

    /// 秘密と履歴をディスクに残せるか
    pub fn saves(&self) -> bool {
        true
    }

    /// 保存できない間に画面に出す文。DPAPI では常に保存できる
    pub fn notice(&self) -> Option<String> {
        None
    }

    /// ロックの解除か保管先の作成を頼むボタンに出す文。DPAPI では頼むことが無い
    pub fn prompt_button(&self) -> Option<&'static str> {
        None
    }

    /// ロックの解除か保管先の作成を頼んでも保存できないときに出す文。DPAPI では頼むことが無い
    pub fn prompt_failure(&self) -> Option<&'static str> {
        None
    }
}

/// 守る手段を得られない理由。DPAPI は常に使えるので、この型の値は存在しない
pub enum Unavailable {}

impl Unavailable {
    pub fn no_provider(&self) -> bool {
        match *self {}
    }

    pub fn locked(&self) -> bool {
        match *self {}
    }

    pub fn message(&self) -> &'static str {
        match *self {}
    }

    pub fn unsaved_vault(&self) -> Option<Vault> {
        match *self {}
    }
}

pub fn open_vault(_protection: Option<&serde_json::Value>) -> Result<Vault, Unavailable> {
    Ok(Vault)
}

/// 設定ファイルの記録に合う守り方を得る関数を作る
pub fn opener() -> impl Fn(Option<&serde_json::Value>) -> Result<Vault, Unavailable> {
    open_vault
}

/// DPAPI にはロックが無いので、`opener` と同じ
pub fn unlocking_opener() -> impl Fn(Option<&serde_json::Value>) -> Result<Vault, Unavailable> {
    opener()
}

/// DPAPI には利用者に許しを求める操作が無いので、`opener` と同じ
pub fn prompting_opener() -> impl Fn(Option<&serde_json::Value>) -> Result<Vault, Unavailable> {
    opener()
}

/// DPAPI には削除する鍵が無いので、何もしない
pub fn forget(_record: &serde_json::Value) {}

fn dpapi(b: &[u8], seal: bool) -> io::Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: b.len() as u32,
        pbData: b.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input は呼び出しの間有効で、API は書き換えない。出力は LocalFree で解放する
    unsafe {
        if seal {
            CryptProtectData(
                &input,
                w!("clipferry"),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
        .map_err(err)?;
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(v)
    }
}

/// 端末ごとのフォルダーに分けずに使う保存先。無ければ None
pub fn default_dir() -> Option<PathBuf> {
    None
}

pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".into())
}

pub fn user_name() -> String {
    std::env::var("USERNAME").unwrap_or_else(|_| "User".into())
}

// ---- 自動起動（HKCU\...\Run） --------------------------------------------

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_NAME: PCWSTR = w!("clipferry");

fn run_command() -> io::Result<OsString> {
    let mut s = OsString::from("\"");
    s.push(std::env::current_exe()?);
    s.push("\" --hidden");
    Ok(s)
}

/// いまの exe が登録されているときだけ true。別の場所の exe が残っていれば false
pub fn autostart() -> bool {
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: buf は len バイトの書き込み先として有効
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_NAME,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if r != ERROR_SUCCESS {
        return false;
    }
    let n = buf.iter().position(|c| *c == 0).unwrap_or(0);
    run_command().is_ok_and(|c| OsString::from_wide(&buf[..n]) == c)
}

pub fn set_autostart(on: bool) -> io::Result<()> {
    // SAFETY: 値は呼び出しの間有効な、終端付きの UTF-16
    let r = unsafe {
        if on {
            let v = wide(run_command()?);
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_NAME,
                REG_SZ.0,
                Some(v.as_ptr().cast()),
                (v.len() * 2) as u32,
            )
        } else {
            match RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME) {
                ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
                r => r,
            }
        }
    };
    r.ok().map_err(err)
}

// ---- ファイルの選択 ---------------------------------------------------------

/// 保存先を選ぶ画面を開き、選ばれたパスを返す。取り消されたら `None`
/// 画面を閉じるまで戻らないので、ウィンドウのスレッドから呼ばない
/// `owner` は画面を開いている間操作させないウィンドウ
pub fn save_file_dialog(owner: Option<isize>, file_name: &str) -> io::Result<Option<PathBuf>> {
    file_dialog(owner, file_name, true)
}

/// 開くファイルを選ぶ画面を開き、選ばれたパスを返す
/// それ以外は `save_file_dialog` と同じ
pub fn open_file_dialog(owner: Option<isize>) -> io::Result<Option<PathBuf>> {
    file_dialog(owner, "", false)
}

fn file_dialog(owner: Option<isize>, file_name: &str, save: bool) -> io::Result<Option<PathBuf>> {
    // SAFETY: 初期化と解除はこのスレッドで対にする。COM のオブジェクトは show_file_dialog の中で解放される
    unsafe {
        // 画面に読み込まれるシェル拡張には、STA を必要とするものがある
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok()
            .map_err(err)?;
        let result = show_file_dialog(owner, file_name, save);
        CoUninitialize();
        result
    }
}

/// COM を初期化したスレッドで呼ぶ
/// エラーは COM のオブジェクトを持ち得るので、`io::Error` に直して返す
fn show_file_dialog(
    owner: Option<isize>,
    file_name: &str,
    save: bool,
) -> io::Result<Option<PathBuf>> {
    let name = wide(file_name);
    let filter = [COMDLG_FILTERSPEC {
        pszName: w!("JSON ファイル (*.json)"),
        pszSpec: w!("*.json"),
    }];
    // SAFETY: 渡す文字列は呼び出しの間有効。GetDisplayName の文字列は写した後に解放する
    unsafe {
        let dialog: IFileDialog = if save {
            CoCreateInstance::<_, IFileSaveDialog>(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)
                .map_err(err)?
                .into()
        } else {
            CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
                .map_err(err)?
                .into()
        };
        let options = dialog.GetOptions().map_err(err)?
            | FOS_NOCHANGEDIR
            | FOS_FORCEFILESYSTEM
            | if save {
                FOS_OVERWRITEPROMPT
            } else {
                FOS_FILEMUSTEXIST
            };
        dialog.SetOptions(options).map_err(err)?;
        dialog.SetFileTypes(&filter).map_err(err)?;
        dialog.SetDefaultExtension(w!("json")).map_err(err)?;
        dialog.SetFileName(PCWSTR(name.as_ptr())).map_err(err)?;
        if let Err(e) = dialog.Show(owner.map(|h| HWND(h as *mut _))) {
            return if e.code() == ERROR_CANCELLED.to_hresult() {
                Ok(None)
            } else {
                Err(err(e))
            };
        }
        let item = dialog.GetResult().map_err(err)?;
        let path = item.GetDisplayName(SIGDN_FILESYSPATH).map_err(err)?;
        let result = PathBuf::from(OsString::from_wide(path.as_wide()));
        CoTaskMemFree(Some(path.0.cast()));
        Ok(Some(result))
    }
}

// ---- ファイアウォール ------------------------------------------------------

pub const HAS_FIREWALL: bool = true;

/// この exe への受信を許可する。以前に拒否した規則が残っていると許可より優先されるので、先に消す
pub fn allow_firewall() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let exe = exe.display();
    let args = wide(format!(
        "/d /c \"netsh advfirewall firewall delete rule name=all dir=in program=\"{exe}\" & \
         netsh advfirewall firewall add rule name=clipferry dir=in action=allow program=\"{exe}\" profile=private,domain\""
    ));
    // SAFETY: args は終端付きの UTF-16
    unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            w!("cmd.exe"),
            PCWSTR(args.as_ptr()),
            None,
            SW_HIDE,
        )
    };
}

// ---- 起動・終了 -----------------------------------------------------------

/// すでに動いていれば、そちらのウィンドウを開かせて false を返す
pub fn single_instance() -> bool {
    // SAFETY: 引数はすべて定数。ミューテックスはプロセス終了まで保持する
    unsafe {
        let m = CreateMutexW(None, false, w!(r"Local\clipferry"));
        if m.is_ok() && GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(h) = FindWindowExW(None, None, CLASS, None) {
                let mut pid = 0;
                GetWindowThreadProcessId(h, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid);
                let _ = PostMessageW(Some(h), WM_OPEN, WPARAM(0), LPARAM(0));
            }
            return false;
        }
    }
    true
}

/// クリップボード監視・トレイ・ホットキーを受け持つスレッドを始める
pub fn start_shell(app: Arc<App>) -> io::Result<()> {
    let _ = APP.set(app);
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("clipferry-shell".into())
        .spawn(move || {
            // SAFETY: ウィンドウの作成からメッセージループまで、すべてこのスレッドで行う
            unsafe {
                let h = match create_window() {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = tx.send(Err(err(e)));
                        return;
                    }
                };
                HWND_SHELL.store(h.0 as isize, Ordering::Release);
                add_tray(h);
                register_hotkey(h);
                let r = AddClipboardFormatListener(h);
                let _ = tx.send(r.map_err(err));
                let mut m = MSG::default();
                while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                    DispatchMessageW(&m);
                }
            }
        })?;
    rx.recv()
        .unwrap_or_else(|_| Err(io::Error::other("監視スレッドを開始できません")))
}

pub fn stop_shell() {
    post(WM_STOP);
}

unsafe fn create_window() -> windows::core::Result<HWND> {
    unsafe {
        TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        // 「TaskbarCreated」はメッセージ専用ウィンドウには届かないので、表示しない通常のウィンドウにする
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            w!("clipferry"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(inst),
            None,
        )
    }
}

extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(app) = APP.get() else {
        // SAFETY: 受け取った引数をそのまま渡す
        return unsafe { DefWindowProcW(h, msg, wp, lp) };
    };
    // SAFETY: h はこのスレッドが作ったウィンドウ
    unsafe {
        match msg {
            WM_CLIPBOARDUPDATE => {
                READ_TRIES.set(0);
                // 続けて何度も書き換えるアプリがあるので、少し待ってから読む
                SetTimer(Some(h), TIMER_READ, 120, None);
            }
            WM_TIMER if wp.0 == TIMER_READ => {
                let _ = KillTimer(Some(h), TIMER_READ);
                match read_clipboard(h, app.respect_exclusion()) {
                    Ok(Some(raw)) => app.copied(raw),
                    Ok(None) => {}
                    // 他のアプリが開いている間は読めないので、しばらく繰り返す
                    Err(_) if READ_TRIES.get() < 20 => {
                        READ_TRIES.set(READ_TRIES.get() + 1);
                        SetTimer(Some(h), TIMER_READ, 100, None);
                    }
                    Err(e) => app
                        .engine()
                        .log(format!("クリップボードを読めません: {}", e.message())),
                }
            }
            WM_SET_CLIP => {
                SET_TRIES.set(0);
                flush_pending(h, app);
            }
            WM_TIMER if wp.0 == TIMER_SET => {
                let _ = KillTimer(Some(h), TIMER_SET);
                flush_pending(h, app);
            }
            WM_HOTKEY | WM_OPEN => app.open_window(),
            WM_HOTKEY_CHANGED => register_hotkey(h),
            WM_TOOLTIP => {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &tray_data(h));
            }
            WM_NOTICE => {
                for (title, text) in std::mem::take(&mut *lock(&NOTICES)) {
                    let mut d = tray_data(h);
                    d.uFlags |= NIF_INFO;
                    d.dwInfoFlags = NIIF_USER | NIIF_NOSOUND;
                    copy_wide(&mut d.szInfoTitle, &title);
                    copy_wide(&mut d.szInfo, &text);
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
                }
            }
            WM_TRAY => match (lp.0 as u32) & 0xffff {
                WM_LBUTTONUP | NIN_SELECT => app.open_window(),
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(h, app),
                _ => {}
            },
            WM_STOP => {
                let _ = RemoveClipboardFormatListener(h);
                let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(h));
                HWND_SHELL.store(0, Ordering::Release);
                let _ = DestroyWindow(h);
            }
            WM_DESTROY => PostQuitMessage(0),
            // エクスプローラーが再起動したら、アイコンを付け直す
            m if m != 0 && m == TASKBAR_CREATED.get() => add_tray(h),
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
    }
    LRESULT(0)
}

/// 作ったばかりのウィンドウにアイコンを付け、前面に出す。
/// eframe も付けるが、開いた瞬間にアクティブでないと付かない
pub fn adopt_window(hwnd: isize) {
    let h = HWND(hwnd as *mut _);
    // SAFETY: h は呼び出し元のスレッドが作ったウィンドウ。アイコンは LR_SHARED なので解放は不要
    unsafe {
        let Ok(inst) = GetModuleHandleW(None) else {
            return;
        };
        for (kind, w, hh) in [
            (ICON_BIG, SM_CXICON, SM_CYICON),
            (ICON_SMALL, SM_CXSMICON, SM_CYSMICON),
        ] {
            let (w, hh) = (GetSystemMetrics(w), GetSystemMetrics(hh));
            if let Ok(i) = LoadImageW(
                Some(inst.into()),
                PCWSTR(std::ptr::without_provenance(1)),
                IMAGE_ICON,
                w,
                hh,
                LR_SHARED,
            ) {
                SendMessageW(
                    h,
                    WM_SETICON,
                    Some(WPARAM(kind as usize)),
                    Some(LPARAM(i.0 as isize)),
                );
            }
        }
        let _ = SetForegroundWindow(h);
    }
}

// ---- トレイ ----------------------------------------------------------------

fn copy_wide<const N: usize>(dst: &mut [u16; N], s: &str) {
    let mut v: Vec<u16> = s.encode_utf16().take(N - 1).collect();
    // サロゲートペアの途中で切れたら、その 1 つを捨てる
    if v.last().is_some_and(|c| (0xd800..0xdc00).contains(c)) {
        v.pop();
    }
    dst.fill(0);
    dst[..v.len()].copy_from_slice(&v);
}

unsafe fn tray_data(h: HWND) -> NOTIFYICONDATAW {
    let mut d = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: h,
        uID: TRAY_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        ..Default::default()
    };
    // SAFETY: アイコンは exe のリソース ID 1。LR_SHARED なので解放は不要
    unsafe {
        let (w, h) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        if let Ok(inst) = GetModuleHandleW(None)
            && let Ok(i) = LoadImageW(
                Some(inst.into()),
                PCWSTR(std::ptr::without_provenance(1)),
                IMAGE_ICON,
                w,
                h,
                LR_SHARED,
            )
        {
            d.hIcon = HICON(i.0);
        }
    }
    let tip = match PEERS.load(Ordering::Relaxed) {
        0 | usize::MAX => "clipferry — 接続なし".into(),
        n => format!("clipferry — {n} 台と接続中"),
    };
    copy_wide(&mut d.szTip, &tip);
    d
}

unsafe fn add_tray(h: HWND) {
    // SAFETY: 構造体は呼び出しの間有効
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &tray_data(h));
    }
}

unsafe fn show_menu(h: HWND, app: &App) {
    // SAFETY: メニューはこの関数の中で作って破棄する
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(m, MF_STRING, MENU_OPEN, w!("開く"));
        let check = if app.paused() {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        let _ = AppendMenuW(m, MF_STRING | check, MENU_PAUSE, w!("共有を一時停止"));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(m, MF_STRING, MENU_QUIT, w!("終了"));
        let _ = SetMenuDefaultItem(m, MENU_OPEN as u32, 0);
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        // 前面にしておかないと、メニューの外をクリックしても閉じない
        let _ = SetForegroundWindow(h);
        let id = TrackPopupMenu(
            m,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            p.x,
            p.y,
            None,
            h,
            None,
        );
        let _ = PostMessageW(Some(h), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        match id.0 as usize {
            MENU_OPEN => app.open_window(),
            MENU_PAUSE => app.set_paused(!app.paused()),
            MENU_QUIT => app.quit(),
            _ => {}
        }
    }
}

pub fn set_tooltip(peers: usize) {
    if PEERS.swap(peers, Ordering::Relaxed) != peers {
        post(WM_TOOLTIP);
    }
}

pub fn notify(title: &str, text: &str) {
    lock(&NOTICES).push_back((title.to_owned(), text.to_owned()));
    post(WM_NOTICE);
}

// ---- ホットキー --------------------------------------------------------------

pub fn reload_hotkey() {
    post(WM_HOTKEY_CHANGED);
}

unsafe fn register_hotkey(h: HWND) {
    let Some(app) = APP.get() else { return };
    let k = lock(&app.config).ui.hotkey;
    let mut m = MOD_NOREPEAT;
    for (on, f) in [
        (k.ctrl, MOD_CONTROL),
        (k.alt, MOD_ALT),
        (k.shift, MOD_SHIFT),
        (k.win, MOD_WIN),
    ] {
        if on {
            m |= f;
        }
    }
    // SAFETY: h はこのスレッドのウィンドウ
    let r = unsafe {
        let _ = UnregisterHotKey(Some(h), HOTKEY_ID);
        if k.enabled {
            RegisterHotKey(Some(h), HOTKEY_ID, m, k.key as u32)
        } else {
            Ok(())
        }
    };
    *lock(&app.hotkey_error) = r.err().map(|_| format!("{k} は他のアプリが使っています"));
    app.repaint();
}

// ---- クリップボード -----------------------------------------------------------

struct Open;

impl Open {
    unsafe fn new(h: HWND) -> windows::core::Result<Self> {
        // SAFETY: h は呼び出し元スレッドのウィンドウ
        unsafe { OpenClipboard(Some(h)) }?;
        Ok(Self)
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: new で開いたものを閉じる
        let _ = unsafe { CloseClipboard() };
    }
}

fn format(name: PCWSTR) -> u32 {
    // SAFETY: name は終端付きの定数
    unsafe { RegisterClipboardFormatW(name) }
}

/// 自分が入れたことを示す印
fn marker() -> u32 {
    format(w!("clipferry.origin"))
}

fn has(f: u32) -> bool {
    // SAFETY: 引数は値だけ
    f != 0 && unsafe { IsClipboardFormatAvailable(f) }.is_ok()
}

/// クリップボードを開いた状態で呼ぶ
unsafe fn get(f: u32) -> Option<Vec<u8>> {
    // SAFETY: 閉じるまでハンドルは有効。ロックしている間に複製する
    unsafe {
        let g = HGLOBAL(GetClipboardData(f).ok()?.0);
        let n = GlobalSize(g);
        let p = GlobalLock(g);
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p.cast::<u8>(), n).to_vec();
        let _ = GlobalUnlock(g);
        Some(v)
    }
}

/// クリップボードを開いて空にした状態で呼ぶ
unsafe fn put(f: u32, data: &[u8]) -> windows::core::Result<()> {
    // SAFETY: 確保した領域は data と同じ長さ。成功すると所有権は OS に移る
    unsafe {
        let g = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1))?;
        let p = GlobalLock(g);
        if p.is_null() {
            let e = windows::core::Error::from_thread();
            let _ = GlobalFree(Some(g));
            return Err(e);
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p.cast::<u8>(), data.len());
        let _ = GlobalUnlock(g);
        if let Err(e) = SetClipboardData(f, Some(HANDLE(g.0))) {
            let _ = GlobalFree(Some(g));
            return Err(e);
        }
    }
    Ok(())
}

/// パスワード管理アプリなどが「履歴に残さない・他の端末へ送らない」と指定しているか
unsafe fn is_excluded() -> bool {
    if has(format(w!("ExcludeClipboardContentFromMonitorProcessing"))) {
        return true;
    }
    [
        w!("CanIncludeInClipboardHistory"),
        w!("CanUploadToCloudClipboard"),
    ]
    .into_iter()
    .any(|n| {
        let f = format(n);
        // SAFETY: 呼び出し元がクリップボードを開いている
        has(f) && unsafe { get(f) }.is_some_and(|b| b.len() >= 4 && b[..4] == [0; 4])
    })
}

unsafe fn read_clipboard(h: HWND, respect: bool) -> windows::core::Result<Option<RawClip>> {
    // SAFETY: _open が生きている間はクリップボードを開いている
    unsafe {
        let _open = Open::new(h)?;
        if has(marker()) || (respect && is_excluded()) {
            return Ok(None);
        }
        if has(u32::from(CF_HDROP.0)) {
            let files = GetClipboardData(CF_HDROP.0.into())
                .map(|x| drop_files(HDROP(x.0)))
                .unwrap_or_default();
            return Ok((!files.is_empty()).then_some(RawClip::Files(files)));
        }
        // 表計算ソフトなどは文字と画像の両方を入れるので、文字を優先する
        if let Some(b) = has(CF_UNICODETEXT.0.into())
            .then(|| get(CF_UNICODETEXT.0.into()))
            .flatten()
        {
            let u: Vec<u16> = b
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .take_while(|c| *c != 0)
                .collect();
            if !u.is_empty() {
                return Ok(Some(RawClip::Text(
                    String::from_utf16_lossy(&u).replace("\r\n", "\n"),
                )));
            }
        }
        let png = format(w!("PNG"));
        if let Some(b) = has(png).then(|| get(png)).flatten()
            && let Some(p) = dib::trim_png(&b)
        {
            return Ok(Some(RawClip::Png(p.to_vec())));
        }
        Ok(has(CF_DIB.0.into())
            .then(|| get(CF_DIB.0.into()))
            .flatten()
            .map(RawClip::Dib))
    }
}

unsafe fn drop_files(d: HDROP) -> Vec<PathBuf> {
    // SAFETY: d はクリップボードを閉じるまで有効
    unsafe {
        let n = DragQueryFileW(d, u32::MAX, None);
        (0..n)
            .map(|i| {
                let mut b = vec![0u16; DragQueryFileW(d, i, None) as usize + 1];
                let len = DragQueryFileW(d, i, Some(&mut b)) as usize;
                PathBuf::from(OsString::from_wide(&b[..len]))
            })
            .collect()
    }
}

pub fn set_clipboard(c: SetClip) {
    let mut q = lock(&PENDING);
    // 間に合わなかった古いものは、入れても上書きされるだけなので捨てる
    q.clear();
    q.push_back(c);
    drop(q);
    post(WM_SET_CLIP);
}

unsafe fn flush_pending(h: HWND, app: &App) {
    let Some(c) = lock(&PENDING).pop_front() else {
        return;
    };
    // SAFETY: h はこのスレッドのウィンドウ
    if let Err(e) = unsafe { write_clipboard(h, &c) } {
        if SET_TRIES.get() < 20 {
            SET_TRIES.set(SET_TRIES.get() + 1);
            let mut q = lock(&PENDING);
            if q.is_empty() {
                q.push_back(c);
            }
            // SAFETY: 同上
            unsafe { SetTimer(Some(h), TIMER_SET, 100, None) };
        } else {
            app.engine()
                .log(format!("クリップボードに入れられません: {}", e.message()));
        }
    }
}

unsafe fn write_clipboard(h: HWND, c: &SetClip) -> windows::core::Result<()> {
    // SAFETY: _open が生きている間はクリップボードを開いている
    unsafe {
        let _open = Open::new(h)?;
        EmptyClipboard()?;
        put(marker(), &[1])?;
        match c {
            SetClip::Text(t) | SetClip::Secret(t) => {
                if matches!(c, SetClip::Secret(_)) {
                    put(
                        format(w!("ExcludeClipboardContentFromMonitorProcessing")),
                        &[0; 4],
                    )?;
                    put(format(w!("CanIncludeInClipboardHistory")), &[0; 4])?;
                    put(format(w!("CanUploadToCloudClipboard")), &[0; 4])?;
                }
                // Windows の改行に直す。元から CRLF のものは二重にしない
                let t = t.replace("\r\n", "\n").replace('\n', "\r\n");
                let b: Vec<u8> = wide(&t).into_iter().flat_map(u16::to_le_bytes).collect();
                put(CF_UNICODETEXT.0.into(), &b)?;
            }
            SetClip::Image { png, dib } => {
                put(format(w!("PNG")), png)?;
                put(CF_DIB.0.into(), dib)?;
            }
            SetClip::Files(files) => {
                // DROPFILES: pFiles, pt.x, pt.y, fNC, fWide
                let mut b: Vec<u8> = [20u32, 0, 0, 0, 1]
                    .into_iter()
                    .flat_map(u32::to_le_bytes)
                    .collect();
                for f in files {
                    b.extend(wide(f).into_iter().flat_map(u16::to_le_bytes));
                }
                b.extend_from_slice(&[0, 0]);
                put(CF_HDROP.0.into(), &b)?;
                // 貼り付け先で「移動」ではなく「コピー」になるようにする
                put(format(w!("Preferred DropEffect")), &1u32.to_le_bytes())?;
            }
        }
    }
    Ok(())
}
