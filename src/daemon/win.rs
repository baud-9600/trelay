use anyhow::{Context, Result, bail};
use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;
use typerelay_client::database::{DatabaseSnapshot, Watcher};
use typerelay_client::settings::SettingsStore;
use typerelay_core::{Engine, Expansion, FeedResult, Input};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, GetKeyboardState, INPUT, INPUT_0, INPUT_KEYBOARD,
    KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, ToUnicodeEx, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_LWIN,
    VK_MENU, VK_RETURN, VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_V,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallNextHookEx, CopyIcon, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HICON, IDI_APPLICATION, IMAGE_FLAGS,
    KBDLLHOOKSTRUCT, KillTimer, MENU_ITEM_FLAGS, MF_SEPARATOR, MF_STRING, MSG, PostQuitMessage,
    LoadIconW, RegisterClassW, SetForegroundWindow, SetTimer, SetWindowsHookExW, TPM_BOTTOMALIGN,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN,
    WM_TIMER, WM_XBUTTONDOWN, WNDCLASSW, WS_OVERLAPPED,
};

const MARKER: usize = 0x5452_4c59;

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static TRAY_LOG: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

const WM_TRAY: u32 = WM_APP + 1;

struct Tray {
    hwnd: HWND,
    icon: HICON,
    data: NOTIFYICONDATAW,
    owned_icon: bool,
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data);
            let _ = DestroyWindow(self.hwnd);
            if self.owned_icon {
                let _ = DestroyIcon(self.icon);
            }
        }
    }
}

fn load_icon() -> Result<(HICON, bool)> {
    let bytes = include_bytes!("../../assets/trelay.ico");
    if bytes.len() < 6 || bytes[2..4] != [1, 0] {
        bail!("the embedded icon is not an ICO file");
    }
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    let mut best: Option<(u8, usize, usize)> = None;
    for index in 0..count {
        let entry = &bytes[6 + index * 16..6 + (index + 1) * 16];
        let width = entry[0];
        let size = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
        if best.is_none_or(|(current, _, _)| width > current) {
            best = Some((width, offset, size));
        }
    }
    let (_, offset, size) = best.context("the embedded icon has no image")?;
    match unsafe {
        CreateIconFromResourceEx(
            &bytes[offset..offset + size],
            true,
            0x0003_0000,
            0,
            0,
            IMAGE_FLAGS(0),
        )
    } {
        Ok(icon) => Ok((icon, true)),
        Err(error) => {
            eprintln!("trelay: embedded tray icon failed ({error}); using the default icon");
            let shared = unsafe { LoadIconW(None, IDI_APPLICATION) }
                .context("cannot load the default tray icon")?;
            let icon = unsafe { CopyIcon(shared) }.context("cannot copy the default tray icon")?;
            Ok((icon, true))
        }
    }
}

fn create_tray(root: &std::path::Path) -> Result<Tray> {
    let (icon, owned_icon) = load_icon()?;
    let module = unsafe { GetModuleHandleW(None) }.context("cannot get the module handle")?;
    let instance = HINSTANCE(module.0);
    let class = WNDCLASSW {
        lpfnWndProc: Some(tray_proc),
        hInstance: instance,
        lpszClassName: windows::core::w!("trelay-tray"),
        ..Default::default()
    };
    let atom = unsafe { RegisterClassW(&class) };
    if atom == 0 {
        unsafe {
            let _ = DestroyIcon(icon);
        }
        bail!(
            "cannot register the tray window class (Windows error {:?})",
            unsafe { windows::Win32::Foundation::GetLastError() }
        );
    }
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows::core::w!("trelay-tray"),
            windows::core::w!("trelay"),
            WINDOW_STYLE(WS_OVERLAPPED.0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .context("cannot create the tray window")?;

    let mut data = NOTIFYICONDATAW::default();
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = 1;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    data.hIcon = icon;
    let tip: Vec<u16> = "trelay snippet expander"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    data.szTip[..tip.len()].copy_from_slice(&tip);

    if !unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool() {
        let error = unsafe { windows::Win32::Foundation::GetLastError() };
        unsafe {
            let _ = DestroyWindow(hwnd);
            if owned_icon {
                let _ = DestroyIcon(icon);
            }
        }
        bail!("cannot add the notification-area icon (Windows error {error:?})");
    }
    TRAY_LOG.with(|slot| *slot.borrow_mut() = Some(root.join("run/trelay.log")));
    eprintln!("trelay: tray icon added");
    Ok(Tray { hwnd, icon, data, owned_icon })
}

fn open_log() {
    let path = TRAY_LOG.with(|slot| slot.borrow().clone());
    if let Some(path) = path {
        let _ = std::process::Command::new("notepad.exe").arg(path).spawn();
    }
}

unsafe fn show_menu(hwnd: HWND) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    let _ = AppendMenuW(menu, MF_STRING, 1, windows::core::w!("Open log"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, 2, windows::core::w!("Exit"));
    let mut point = POINT::default();
    let _ = GetCursorPos(&mut point);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        menu,
        TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
        point.x,
        point.y,
        Some(0),
        hwnd,
        None,
    );
    let _ = DestroyMenu(menu);
}

unsafe extern "system" fn tray_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_TRAY {
        match (lparam.0 as u32) & 0xffff {
            WM_RBUTTONUP | WM_CONTEXTMENU => unsafe { show_menu(hwnd) },
            WM_LBUTTONDBLCLK => open_log(),
            _ => {}
        }
        return LRESULT(0);
    }
    if message == WM_COMMAND {
        match wparam.0 & 0xffff {
            1 => open_log(),
            2 => unsafe { PostQuitMessage(0) },
            _ => {}
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

struct State {
    engine: Engine,
    reloads: Watcher<(Option<typerelay_core::Snapshot>, Option<String>)>,
    target: Option<isize>,
    verbose: bool,
}

impl State {
    fn new(root: &std::path::Path) -> Result<Self> {
        let store = DatabaseSnapshot::open(&root.join("snippets"))?;
        let settings = SettingsStore::open(root.join("settings.yml"))?;
        let mut engine = Engine::new(store.snapshot.clone());
        engine
            .set_prefix(&settings.settings.trigger_prefix)
            .map_err(anyhow::Error::msg)?;
        let reloads = store.watch_settings(settings);
        Ok(Self {
            engine,
            reloads,
            target: None,
            verbose: false,
        })
    }

    fn reload(&mut self) {
        while let Some((snapshot, prefix)) = self.reloads.try_recv() {
            if let Some(snapshot) = snapshot {
                self.engine.replace_snapshot(snapshot);
                self.target = None;
            }
            if let Some(prefix) = prefix {
                let _ = self.engine.set_prefix(&prefix);
                self.target = None;
            }
        }
    }

    fn reset(&mut self) {
        self.engine.feed(Input::Cancel);
        self.target = None;
    }

    fn key(&mut self, vk: u32, scan: u32, down: bool) -> bool {
        if !down {
            return false;
        }
        self.reload();
        if is_modifier(vk) {
            return false;
        }
        if modified() {
            self.reset();
            return false;
        }
        let input = input(vk, scan);
        if matches!(input, Input::Character(character) if character == self.engine.prefix()) {
            self.target = Some(unsafe { GetForegroundWindow().0 as isize });
        }
        match self.engine.feed_event(input) {
            FeedResult::Suppress => true,
            FeedResult::Forward => false,
            FeedResult::Expand(expansion) => {
                let Some(target) = self.target.take() else {
                    return false;
                };
                if expansion
                    .template
                    .as_ref()
                    .is_some_and(|template| template.prompted)
                {
                    eprintln!(
                        "trelay: template needs field values; inserting the raw template text"
                    );
                }
                let verbose = self.verbose;
                std::thread::spawn(move || match insert(target, &expansion) {
                    Ok(()) if verbose => {
                        eprintln!("trelay: expanded {} characters", expansion.text.len())
                    }
                    Ok(()) => {}
                    Err(error) => eprintln!("trelay: expansion failed: {error:#}"),
                });
                true
            }
        }
    }
}

fn is_modifier(vk: u32) -> bool {
    matches!(
        vk,
        0x10 | 0x11 | 0x12 | 0x5b | 0x5c | 0xa0 | 0xa1 | 0xa2 | 0xa3 | 0xa4 | 0xa5
    )
}

fn modified() -> bool {
    unsafe {
        let control = GetAsyncKeyState(VK_CONTROL.0 as i32) < 0;
        let alt = GetAsyncKeyState(VK_MENU.0 as i32) < 0;
        let windows =
            GetAsyncKeyState(VK_LWIN.0 as i32) < 0 || GetAsyncKeyState(VK_RWIN.0 as i32) < 0;
        control || alt || windows
    }
}

fn character(vk: u32, scan: u32) -> Option<char> {
    unsafe {
        let window = GetForegroundWindow();
        let thread = GetWindowThreadProcessId(window, None);
        let layout = GetKeyboardLayout(thread);
        let mut state = [0u8; 256];
        GetKeyboardState(&mut state).ok()?;
        if let Some(key) = state.get_mut(vk as usize) {
            *key |= 0x80;
        }
        let mut buffer = [0u16; 8];
        let length = ToUnicodeEx(vk, scan, &state, &mut buffer, 0, Some(layout));
        if length <= 0 {
            return None;
        }
        String::from_utf16(&buffer[..(length as usize).min(buffer.len())])
            .ok()?
            .chars()
            .next()
    }
}

fn input(vk: u32, scan: u32) -> Input {
    match vk {
        0x08 => Input::Backspace,
        0x2e => Input::Delete,
        0x25 => Input::Left,
        0x27 => Input::Right,
        0x20 => Input::Space,
        0x0d => Input::Enter,
        0x09 => Input::Cancel,
        _ => character(vk, scan)
            .map(|character| Input::Character(character.to_ascii_lowercase()))
            .unwrap_or(Input::Cancel),
    }
}

fn key(button: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: button,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                dwExtraInfo: MARKER,
                ..Default::default()
            },
        },
    }
}

fn send(inputs: &[INPUT]) -> Result<()> {
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        bail!("Windows rejected simulated input");
    }
    Ok(())
}

fn insert(target: isize, expansion: &Expansion) -> Result<()> {
    std::thread::sleep(Duration::from_millis(25));
    let current = unsafe { GetForegroundWindow().0 as isize };
    if current != target {
        bail!("the target window is no longer foreground");
    }
    if expansion.erase > 0 {
        let mut removal = Vec::with_capacity(expansion.erase * 2);
        for _ in 0..expansion.erase {
            removal.push(key(VK_BACK, false));
            removal.push(key(VK_BACK, true));
        }
        send(&removal)?;
        std::thread::sleep(Duration::from_millis(30));
    }
    if unsafe { GetForegroundWindow().0 as isize } != target {
        bail!("the target window changed during expansion");
    }

    let previous: Option<String> = clipboard_win::get_clipboard_string().ok();
    clipboard_win::set_clipboard_string(&expansion.text)
        .map_err(|error| anyhow::anyhow!("cannot write the clipboard: {error}"))?;
    send(&[
        key(VK_CONTROL, false),
        key(VK_V, false),
        key(VK_V, true),
        key(VK_CONTROL, true),
    ])?;
    std::thread::sleep(Duration::from_millis(350));
    if let Some(previous) = previous {
        let _ = clipboard_win::set_clipboard_string(&previous);
    }
    Ok(())
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let event = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if event.dwExtraInfo != MARKER {
            let message = wparam.0 as u32;
            let down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
            if down {
                let handled = STATE.with(|slot| {
                    slot.borrow_mut()
                        .as_mut()
                        .is_some_and(|state| state.key(event.vkCode, event.scanCode, down))
                });
                if handled {
                    return LRESULT(1);
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0
        && [
            WM_LBUTTONDOWN,
            WM_RBUTTONDOWN,
            WM_MBUTTONDOWN,
            WM_XBUTTONDOWN,
        ]
        .contains(&(wparam.0 as u32))
    {
        STATE.with(|slot| {
            if let Ok(mut slot) = slot.try_borrow_mut()
                && let Some(state) = slot.as_mut()
            {
                state.reset();
            }
        });
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

struct Hooks(Vec<windows::Win32::UI::WindowsAndMessaging::HHOOK>);
impl Drop for Hooks {
    fn drop(&mut self) {
        for hook in &self.0 {
            unsafe {
                let _ = UnhookWindowsHookEx(*hook);
            }
        }
    }
}

pub fn run(root: PathBuf, verbose: bool, tray: bool) -> Result<()> {
    let mut state = State::new(&root)?;
    state.verbose = verbose;
    let prefix = state.engine.prefix();
    STATE.with(|slot| *slot.borrow_mut() = Some(state));

    let keyboard = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0) }
        .context("cannot install the keyboard hook")?;
    let mouse = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0) }
        .context("cannot install the mouse hook")?;
    let _hooks = Hooks(vec![keyboard, mouse]);
    let timer = unsafe { SetTimer(None, 1, 500, None) };
    if timer == 0 {
        bail!("cannot start the settings reload timer");
    }
    let _tray = if tray {
        match create_tray(&root) {
            Ok(tray) => Some(tray),
            Err(error) => {
                eprintln!("trelay: tray icon unavailable: {error:#}");
                None
            }
        }
    } else {
        None
    };

    eprintln!(
        "trelay: watching for {:?} + abbreviation + Space/Enter; press Ctrl+C to stop",
        prefix
    );
    let mut message = MSG::default();
    loop {
        let result = unsafe { GetMessageW(&mut message, None, 0, 0).0 };
        if result == 0 {
            break;
        }
        if result == -1 {
            unsafe {
                let _ = KillTimer(None, timer);
            }
            bail!("the Windows message loop failed");
        }
        if message.message == WM_TIMER {
            STATE.with(|slot| {
                if let Ok(mut slot) = slot.try_borrow_mut()
                    && let Some(state) = slot.as_mut()
                {
                    state.reload();
                }
            });
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    unsafe {
        let _ = KillTimer(None, timer);
    }
    STATE.with(|slot| slot.borrow_mut().take());
    Ok(())
}

pub fn doctor(open: bool) -> Result<()> {
    let _ = open;
    println!("expansion: ready for `trelay run` (low-level keyboard hook)");
    Ok(())
}
