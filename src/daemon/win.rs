use anyhow::{Context, Result, bail};
use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;
use typerelay_client::database::{DatabaseSnapshot, Watcher};
use typerelay_client::settings::SettingsStore;
use typerelay_core::{Engine, Expansion, FeedResult, Input};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, GetKeyboardState, INPUT, INPUT_0, INPUT_KEYBOARD,
    KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, ToUnicodeEx, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_LWIN,
    VK_MENU, VK_RETURN, VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
    KBDLLHOOKSTRUCT, KillTimer, MSG, SetTimer, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN,
    WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_TIMER, WM_XBUTTONDOWN,
};

const MARKER: usize = 0x5452_4c59;

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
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

    let previous = clipboard_win::get_clipboard(clipboard_win::formats::Unicode).ok();
    clipboard_win::set_clipboard(clipboard_win::formats::Unicode, &expansion.text)
        .map_err(|error| anyhow::anyhow!("cannot write the clipboard: {error}"))?;
    send(&[
        key(VK_CONTROL, false),
        key(VK_V, false),
        key(VK_V, true),
        key(VK_CONTROL, true),
    ])?;
    std::thread::sleep(Duration::from_millis(350));
    if let Some(previous) = previous {
        let _ = clipboard_win::set_clipboard(clipboard_win::formats::Unicode, &previous);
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

pub fn run(root: PathBuf, verbose: bool) -> Result<()> {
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
