use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use vrcr_shared::console::OverlayGuard;
use vrcr_shared::windows::KeyEvent;

use super::commands::{Context, Registry};
use super::history::HistoryStore;
use super::input::InputBuffer;
use super::renderer::{Renderer, Services};
use super::text::{ACTIVE_REFRESH, CommandLine, IDLE_REFRESH};

#[derive(Clone, Copy)]
pub struct OutputSupport {
    pub input_is_terminal: bool,
    pub output_supported: bool,
}

pub const STOP_WAIT: Duration = Duration::from_millis(500);
pub const INPUT_POLL: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Enter,
    Backspace,
    Delete,
    Escape,
    Tab,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    CtrlU,
    CtrlL,
    CtrlC,
    Char(char),
    Ignored,
}

#[derive(Debug, Default)]
pub struct KeyDecoder {
    high: Option<u16>,
}

impl KeyDecoder {
    pub fn decode(&mut self, event: KeyEvent) -> Key {
        if event.ctrl {
            match event.vk {
                0x55 => return Key::CtrlU,
                0x4C => return Key::CtrlL,
                0x43 => return Key::CtrlC,
                _ => {}
            }
        }
        match event.vk {
            0x0D => return Key::Enter,
            0x08 => return Key::Backspace,
            0x2E => return Key::Delete,
            0x1B => return Key::Escape,
            0x09 => return Key::Tab,
            0x25 => return Key::Left,
            0x27 => return Key::Right,
            0x24 => return Key::Home,
            0x23 => return Key::End,
            0x26 => return Key::Up,
            0x28 => return Key::Down,
            _ => {}
        }
        match event.character {
            0xD800..=0xDBFF => {
                self.high = Some(event.character);
                Key::Ignored
            }
            0xDC00..=0xDFFF => match self.high.take() {
                Some(high) => char::decode_utf16([high, event.character])
                    .next()
                    .and_then(Result::ok)
                    .map_or(Key::Ignored, Key::Char),
                None => Key::Ignored,
            },
            unit => {
                self.high = None;
                match char::from_u32(u32::from(unit)) {
                    Some(character) if !character.is_control() => Key::Char(character),
                    _ => Key::Ignored,
                }
            }
        }
    }
}

pub fn interactive_allowed(support: OutputSupport, disabled: Option<&str>) -> bool {
    support.input_is_terminal
        && support.output_supported
        && !disabled.is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

pub fn animations_allowed(support: OutputSupport, disabled: Option<&str>) -> bool {
    support.input_is_terminal
        && support.output_supported
        && !disabled.is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

pub struct Core {
    renderer: Renderer,
    history: HistoryStore,
    commands: Registry,
    stopped: AtomicBool,
}

impl Core {
    pub fn new(services: Services, history: HistoryStore) -> Core {
        let input = InputBuffer::new(history.load_history());
        Core {
            renderer: Renderer::new(services, input),
            history,
            commands: Registry::with_defaults(),
            stopped: AtomicBool::new(false),
        }
    }

    pub fn renderer(&self) -> &Renderer {
        &self.renderer
    }

    pub fn commands(&self) -> &Registry {
        &self.commands
    }

    pub fn input_text(&self) -> String {
        self.renderer.input().buffer.text()
    }

    pub fn ghost(&self) -> String {
        self.renderer.input().ghost.clone()
    }

    pub fn handle_key(&self, key: Key) {
        match key {
            Key::CtrlU | Key::Escape => self.edit(|input_buffer| input_buffer.clear(), false),
            Key::CtrlL => self.renderer.clear_screen(),
            Key::CtrlC => {
                self.edit_quiet(|input_buffer| input_buffer.clear(), false);
                self.renderer.warn("input cancelled.");
            }
            Key::Enter => self.submit(),
            Key::Backspace => self.edit(InputBuffer::backspace, true),
            Key::Delete => self.edit(InputBuffer::delete, true),
            Key::Tab => self.complete(true),
            Key::Left => self.edit(InputBuffer::move_left, false),
            Key::Right => {
                let accept = {
                    let state = self.renderer.input();
                    state.buffer.at_end() && !state.ghost.is_empty()
                };
                if accept {
                    self.complete(false);
                } else {
                    self.edit(InputBuffer::move_right, false);
                }
            }
            Key::Home => self.edit(InputBuffer::move_home, false),
            Key::End => self.edit(InputBuffer::move_end, true),
            Key::Up => self.edit(InputBuffer::previous_history, false),
            Key::Down => self.edit(InputBuffer::next_history, false),
            Key::Char(character) => self.edit(|input_buffer| input_buffer.append(character), true),
            Key::Ignored => {}
        }
    }

    fn edit_quiet(&self, callback: impl FnOnce(&mut InputBuffer), suggest: bool) {
        let mut state = self.renderer.input();
        callback(&mut state.buffer);
        state.ghost = if suggest && state.buffer.at_end() {
            self.commands.suggest(&state.buffer.text())
        } else {
            String::new()
        };
    }

    fn edit(&self, callback: impl FnOnce(&mut InputBuffer), suggest: bool) {
        self.edit_quiet(callback, suggest);
        self.redraw();
    }

    fn redraw(&self) {
        if !self.stopped.load(Ordering::SeqCst) {
            self.renderer.render_overlay();
        }
    }

    fn complete(&self, show_when_ambiguous: bool) {
        let text = self.input_text();
        let completion = self.commands.complete(&text);
        if !completion.replacement.is_empty() {
            self.edit(
                |input_buffer| input_buffer.set(&completion.replacement),
                true,
            );
            return;
        }
        if show_when_ambiguous && !completion.suggestions.is_empty() {
            self.renderer
                .render_completions(&text, &completion.suggestions);
        } else {
            self.redraw();
        }
    }

    fn submit(&self) {
        let command_text = {
            let mut state = self.renderer.input();
            state.ghost.clear();
            let text = state.buffer.take().trim().to_owned();
            if !text.is_empty() {
                state.buffer.remember(&text);
            }
            text
        };
        if command_text.is_empty() {
            self.redraw();
            return;
        }
        self.history.record_command(&command_text);
        self.renderer.echo_command(&command_text);
        let parsed = CommandLine::parse(&command_text);
        let Some(command) = self.commands.get(&parsed.verb) else {
            self.renderer
                .render_unknown_command(&parsed.verb, &self.commands.nearest(&parsed.verb, 3));
            return;
        };
        let context = Context {
            renderer: &self.renderer,
            commands: &self.commands,
        };
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| {
            command.run(&context, &parsed.arguments)
        })) {
            let reason = panic
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown".to_owned());
            self.renderer.error(&format!("command failed: {reason}"));
        }
    }
}

struct StopSignal {
    stopped: Mutex<bool>,
    wake: Condvar,
}

impl StopSignal {
    #[cfg(any(windows, target_os = "linux"))]
    fn is_set(&self) -> bool {
        *self
            .stopped
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set(&self) {
        *self
            .stopped
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        self.wake.notify_all();
    }

    fn wait(&self, timeout: Duration) -> bool {
        let guard = self
            .stopped
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (guard, _) = self
            .wake
            .wait_timeout_while(guard, timeout, |flag| !*flag)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard
    }
}

pub struct Terminal {
    core: Arc<Core>,
    signal: Arc<StopSignal>,
    overlay: Mutex<Option<OverlayGuard>>,
    done: Mutex<Vec<Receiver<()>>>,
    started: AtomicBool,
}

impl Terminal {
    pub fn new(services: Services, history: HistoryStore) -> Terminal {
        Terminal {
            core: Arc::new(Core::new(services, history)),
            signal: Arc::new(StopSignal {
                stopped: Mutex::new(false),
                wake: Condvar::new(),
            }),
            overlay: Mutex::new(None),
            done: Mutex::new(Vec::new()),
            started: AtomicBool::new(false),
        }
    }

    pub fn core(&self) -> &Core {
        &self.core
    }

    pub fn start(&self) -> bool {
        if self.started.swap(true, Ordering::SeqCst) || !key_input_available() {
            return false;
        }
        *self
            .overlay
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(self.core.renderer.attach());
        self.core.renderer.log_ready();
        let mut done = self
            .done
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        done.push(self.spawn("terminal-input", input_loop));
        done.push(self.spawn("terminal-render", render_loop));
        true
    }

    fn spawn(&self, name: &str, body: fn(&Core, &StopSignal)) -> Receiver<()> {
        let (sender, receiver) = channel();
        let core = std::sync::Arc::clone(&self.core);
        let signal = std::sync::Arc::clone(&self.signal);
        let spawned = thread::Builder::new().name(name.to_owned()).spawn(move || {
            body(&core, &signal);
            let _ = sender.send(());
        });
        if spawned.is_err() {
            let (sender, receiver) = channel();
            let _ = sender.send(());
            return receiver;
        }
        receiver
    }

    pub fn stop(&self) {
        self.core.stopped.store(true, Ordering::SeqCst);
        self.signal.set();
        drop(
            self.overlay
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take(),
        );
        let waiting: Vec<Receiver<()>> = std::mem::take(
            &mut *self
                .done
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        for receiver in waiting {
            let _ = receiver.recv_timeout(STOP_WAIT);
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.core.stopped.store(true, Ordering::SeqCst);
        self.signal.set();
        drop(
            self.overlay
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take(),
        );
    }
}

fn input_loop(core: &Core, signal: &StopSignal) {
    #[cfg(any(windows, target_os = "linux"))]
    {
        let Some(reader) = vrcr_shared::windows::KeyReader::open() else {
            return;
        };
        let mut decoder = KeyDecoder::default();
        while !signal.is_set() {
            match reader.read(INPUT_POLL) {
                Ok(Some(event)) => {
                    if signal.is_set() {
                        return;
                    }
                    core.handle_key(decoder.decode(event));
                }
                Ok(None) => {}
                Err(_) => return,
            }
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (core, signal);
    }
}

fn render_loop(core: &Core, signal: &StopSignal) {
    loop {
        let interval = if core.renderer.fast_refresh() {
            ACTIVE_REFRESH
        } else {
            IDLE_REFRESH
        };
        if signal.wait(interval) {
            return;
        }
        core.renderer.tick();
        core.renderer.render_overlay();
    }
}

fn key_input_available() -> bool {
    #[cfg(any(windows, target_os = "linux"))]
    {
        vrcr_shared::windows::KeyReader::open().is_some()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}
