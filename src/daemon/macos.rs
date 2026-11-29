use anyhow::{Context, Result, bail};
use core_foundation::runloop::CFRunLoop;
use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventType, CallbackResult, EventField, KeyCode,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use foreign_types::ForeignType;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString, NSWorkspace};
use objc2_foundation::NSString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use typerelay_client::database::DatabaseSnapshot;
use typerelay_client::settings::SettingsStore;
use typerelay_core::{Engine, Expansion, FeedResult, Input};

const MAGIC: i64 = 0x5452_454C_4159; // "TRELAY"
const LISTEN_EVENT: i32 = 1;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn CGEventKeyboardGetUnicodeString(
        event: core_graphics::sys::CGEventRef,
        max: usize,
        actual: *mut usize,
        buffer: *mut u16,
    );
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDCheckAccess(request: i32) -> i32;
    fn IOHIDRequestAccess(request: i32) -> bool;
}

fn accessibility_granted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

fn input_monitoring_granted() -> bool {
    unsafe { IOHIDCheckAccess(LISTEN_EVENT) == 0 }
}

fn request_input_monitoring() -> bool {
    unsafe { IOHIDRequestAccess(LISTEN_EVENT) }
}

fn open_settings(pane: &str) -> Result<()> {
    std::process::Command::new("/usr/bin/open")
        .arg(format!(
            "x-apple.systempreferences:com.apple.preference.security?{pane}"
        ))
        .status()
        .context("Cannot open System Settings")?;
    Ok(())
}

fn open_permission_settings() -> Result<()> {
    open_settings("Privacy_Accessibility")?;
    let _ = open_settings("Privacy_ListenEvent");
    Ok(())
}

fn frontmost_pid() -> Option<i32> {
    let workspace = NSWorkspace::sharedWorkspace();
    let app = workspace.frontmostApplication()?;
    Some(app.processIdentifier())
}

fn unicode_string(event: &CGEvent) -> String {
    let mut buffer = [0u16; 8];
    let mut length = 0usize;
    unsafe {
        CGEventKeyboardGetUnicodeString(
            event.as_ptr(),
            buffer.len(),
            &mut length,
            buffer.as_mut_ptr(),
        );
    }
    String::from_utf16_lossy(&buffer[..length.min(buffer.len())])
}

fn input_for(event: &CGEvent, key: u16) -> Input {
    match key {
        51 => Input::Backspace,
        117 => Input::Delete,
        123 => Input::Left,
        124 => Input::Right,
        49 => Input::Space,
        36 | 76 => Input::Enter,
        53 => Input::Cancel,
        _ => {
            let text = unicode_string(event);
            let mut characters = text.chars();
            match (characters.next(), characters.next()) {
                (Some(character), None) => Input::Character(character.to_ascii_lowercase()),
                _ => Input::Cancel,
            }
        }
    }
}

fn is_modifier(key: u16) -> bool {
    matches!(key, 54 | 55 | 56 | 57 | 58 | 59 | 60 | 61 | 62 | 63)
}

enum Action {
    Keep,
    Drop,
    Expand(i32, Expansion),
}

struct State {
    engine: Engine,
    reloads:
        typerelay_client::database::Watcher<(Option<typerelay_core::Snapshot>, Option<String>)>,
    target: Option<i32>,
    verbose: bool,
}

impl State {
    fn new(root: &std::path::Path) -> Result<Self> {
        let directory = root.join("snippets");
        let store = DatabaseSnapshot::open(&directory)?;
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

    fn handle(&mut self, kind: CGEventType, event: &CGEvent) -> Action {
        if event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA) == MAGIC {
            return Action::Keep;
        }
        self.reload();
        if matches!(
            kind,
            CGEventType::LeftMouseDown | CGEventType::RightMouseDown | CGEventType::OtherMouseDown
        ) {
            self.reset();
            return Action::Keep;
        }
        if !matches!(kind, CGEventType::KeyDown) {
            return Action::Keep;
        }
        let key = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) as u16;
        if is_modifier(key) {
            return Action::Keep;
        }
        if event.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT) != 0
            && matches!(key, 36 | 49 | 76)
        {
            self.reset();
            return Action::Keep;
        }
        let flags = event.get_flags();
        if flags.intersects(
            CGEventFlags::CGEventFlagCommand
                | CGEventFlags::CGEventFlagControl
                | CGEventFlags::CGEventFlagAlternate,
        ) {
            self.reset();
            return Action::Keep;
        }

        let input = input_for(event, key);
        if matches!(input, Input::Character(character) if character == self.engine.prefix()) {
            self.target = frontmost_pid();
        }
        match self.engine.feed_event(input) {
            FeedResult::Suppress => Action::Drop,
            FeedResult::Forward => Action::Keep,
            FeedResult::Expand(expansion) => {
                let Some(pid) = self.target.take() else {
                    return Action::Keep;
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
                Action::Expand(pid, expansion)
            }
        }
    }
}

fn post_key(source: &CGEventSource, key: u16, down: bool, flags: CGEventFlags, pid: i32) {
    if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), key, down) {
        event.set_flags(flags | CGEventFlags::CGEventFlagNonCoalesced);
        event.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, MAGIC);
        event.post_to_pid(pid);
    }
    std::thread::sleep(Duration::from_millis(2));
}

fn insert(pid: i32, expansion: &Expansion) -> Result<()> {
    std::thread::sleep(Duration::from_millis(25));
    if frontmost_pid() != Some(pid) {
        bail!("the target application is no longer frontmost");
    }
    let source = CGEventSource::new(CGEventSourceStateID::Private)
        .map_err(|_| anyhow::anyhow!("cannot create a private event source"))?;

    for _ in 0..expansion.erase {
        post_key(&source, KeyCode::DELETE, true, CGEventFlags::empty(), pid);
        post_key(&source, KeyCode::DELETE, false, CGEventFlags::empty(), pid);
    }

    let board = NSPasteboard::generalPasteboard();
    let previous =
        unsafe { board.stringForType(NSPasteboardTypeString) }.map(|value| value.to_string());
    board.clearContents();
    let text = NSString::from_str(&expansion.text);
    if !board.setString_forType(&text, unsafe { NSPasteboardTypeString }) {
        bail!("cannot write the system clipboard");
    }
    let written = board.changeCount();

    let command = CGEventFlags::CGEventFlagCommand;
    post_key(&source, KeyCode::COMMAND, true, command, pid);
    post_key(&source, KeyCode::ANSI_V, true, command, pid);
    post_key(&source, KeyCode::ANSI_V, false, command, pid);
    post_key(&source, KeyCode::COMMAND, false, CGEventFlags::empty(), pid);
    std::thread::sleep(Duration::from_millis(350));

    if board.changeCount() == written
        && unsafe { board.stringForType(NSPasteboardTypeString) }
            .is_some_and(|value| value.to_string() == expansion.text)
    {
        board.clearContents();
        if let Some(previous) = previous {
            let text = NSString::from_str(&previous);
            let _ = board.setString_forType(&text, unsafe { NSPasteboardTypeString });
        }
    }
    Ok(())
}

pub fn run(root: PathBuf, verbose: bool) -> Result<()> {
    if !accessibility_granted() {
        let _ = open_permission_settings();
        bail!(
            "Accessibility permission is required. Add the terminal you run `trelay` from in \
             System Settings → Privacy & Security → Accessibility, then run `trelay run` again"
        );
    }
    if !input_monitoring_granted() {
        let _ = request_input_monitoring();
        let _ = open_settings("Privacy_ListenEvent");
        bail!(
            "Input Monitoring permission is required. Add the terminal you run `trelay` from in \
             System Settings → Privacy & Security → Input Monitoring, then run `trelay run` again"
        );
    }

    let mut state = State::new(&root)?;
    state.verbose = verbose;
    let state = Arc::new(Mutex::new(state));
    let callback_state = state.clone();

    let prefix = state
        .lock()
        .map(|state| state.engine.prefix())
        .unwrap_or(';');
    eprintln!(
        "trelay: watching for {:?} + abbreviation + Space/Enter; press Ctrl+C to stop",
        prefix
    );

    CGEventTap::with_enabled(
        CGEventTapLocation::HID,
        CGEventTapPlacement::HeadInsertEventTap,
        CGEventTapOptions::Default,
        vec![
            CGEventType::KeyDown,
            CGEventType::KeyUp,
            CGEventType::LeftMouseDown,
            CGEventType::RightMouseDown,
            CGEventType::OtherMouseDown,
        ],
        move |_, kind, event| {
            if let Ok(mut state) = callback_state.try_lock() {
                match state.handle(kind, event) {
                    Action::Drop => return CallbackResult::Drop,
                    Action::Keep => return CallbackResult::Keep,
                    Action::Expand(pid, expansion) => {
                        let verbose = state.verbose;
                        std::thread::spawn(move || {
                            if let Err(error) = insert(pid, &expansion) {
                                eprintln!("trelay: expansion failed: {error:#}");
                            } else if verbose {
                                eprintln!("trelay: expanded {} characters", expansion.text.len());
                            }
                        });
                        return CallbackResult::Drop;
                    }
                }
            }
            CallbackResult::Keep
        },
        move || CFRunLoop::run_current(),
    )
    .map_err(|_| {
        anyhow::anyhow!(
            "cannot monitor keyboard events; grant Accessibility and Input Monitoring, then retry"
        )
    })?;
    Ok(())
}

pub fn doctor(open: bool) -> Result<()> {
    let accessibility = accessibility_granted();
    let monitoring = input_monitoring_granted();
    println!(
        "accessibility: {}",
        if accessibility { "granted" } else { "missing" }
    );
    println!(
        "input monitoring: {}",
        if monitoring { "granted" } else { "missing" }
    );
    if !accessibility || !monitoring {
        println!(
            "expansion: run `trelay doctor --open`, add the terminal to both panes, then retry"
        );
    } else {
        println!("expansion: ready for `trelay run`");
    }
    if open {
        open_permission_settings()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use typerelay_client::database::Database;

    fn key(code: u16, text: Option<char>) -> CGEvent {
        let source = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
        let event = CGEvent::new_keyboard_event(source, code, true).unwrap();
        if let Some(character) = text {
            event.set_string(&character.to_string());
        }
        event
    }

    fn fixture() -> (tempfile::TempDir, State) {
        let root = tempfile::tempdir().unwrap();
        let db = Database::open(&root.path().join("snippets")).unwrap();
        db.import(
            "Personal",
            "matches: [{trigger: email, replace: hello@example.com}]",
        )
        .unwrap();
        let state = State::new(root.path()).unwrap();
        (root, state)
    }

    fn type_prefix(state: &mut State) {
        for (code, character) in [
            (41, ';'),
            (14, 'e'),
            (46, 'm'),
            (0, 'a'),
            (34, 'i'),
            (37, 'l'),
        ] {
            let _ = state.handle(CGEventType::KeyDown, &key(code, Some(character)));
        }
    }

    #[test]
    fn prefix_abbreviation_and_space_produce_the_expansion() {
        let (_root, mut state) = fixture();
        type_prefix(&mut state);
        state.target = Some(4242);
        match state.handle(CGEventType::KeyDown, &key(49, None)) {
            Action::Expand(pid, expansion) => {
                assert_eq!(pid, 4242);
                assert_eq!(expansion.text, "hello@example.com");
                assert_eq!(expansion.erase, 6);
            }
            _ => panic!("expected an expansion"),
        }
    }

    #[test]
    fn command_and_control_cancel_the_candidate() {
        let (_root, mut state) = fixture();
        type_prefix(&mut state);
        state.target = Some(4242);
        let source = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
        let event = CGEvent::new_keyboard_event(source, 49, true).unwrap();
        event.set_flags(CGEventFlags::CGEventFlagCommand);
        assert!(matches!(
            state.handle(CGEventType::KeyDown, &event),
            Action::Keep
        ));
        assert!(state.target.is_none());
    }

    #[test]
    fn shift_does_not_block_expansion() {
        let (_root, mut state) = fixture();
        for (code, character) in [
            (41, ';'),
            (14, 'E'),
            (46, 'M'),
            (0, 'A'),
            (34, 'I'),
            (37, 'L'),
        ] {
            let source = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
            let event = CGEvent::new_keyboard_event(source, code, true).unwrap();
            event.set_string(&character.to_string());
            event.set_flags(CGEventFlags::CGEventFlagShift);
            let _ = state.handle(CGEventType::KeyDown, &event);
        }
        state.target = Some(4242);
        let source = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
        let space = CGEvent::new_keyboard_event(source, 49, true).unwrap();
        assert!(matches!(
            state.handle(CGEventType::KeyDown, &space),
            Action::Expand(_, _)
        ));
    }
}
