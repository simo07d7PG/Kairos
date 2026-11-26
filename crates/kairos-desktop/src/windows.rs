//! Windows backend: `xcap` captures the screen, `enigo` sends mouse and
//! keyboard input, and UI Automation describes the controls of the window
//! in front. A background thread watches for the emergency stop shortcut.

use std::{
    collections::VecDeque,
    fmt::Display,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use enigo::{Axis, Button, Coordinate, Direction, Enigo, Keyboard, Mouse, Settings};
use image::RgbaImage;

use crate::{
    Desktop, DesktopError, Screenshot, Support,
    action::{Action, Key, KeyCombo, Modifier, MouseButton, NamedKey, ScrollDirection},
    encode,
    geometry::Geometry,
};

/// Presses of Ctrl+Alt+Esc seen since start-up.
static STOP_PRESSES: AtomicU64 = AtomicU64::new(0);

/// The user counts as active if they used the mouse or keyboard this
/// recently, and after Kairos's own last input.
const USER_ACTIVE_WINDOW: Duration = Duration::from_millis(1500);
const OWN_INPUT_TOLERANCE: Duration = Duration::from_millis(300);

const MAX_UI_NODES: usize = 3000;
const MAX_UI_DEPTH: usize = 30;

struct PlatformDesktop {
    /// Geometry of the last screenshot; Claude's coordinates refer to it.
    geometry: Mutex<Option<Geometry>>,
    last_input: Mutex<Option<Instant>>,
}

pub(crate) fn exclude_window_from_capture(hwnd: isize, exclude: bool) -> Result<(), DesktopError> {
    win32::set_capture_excluded(hwnd, exclude).map_err(failed)
}

pub(crate) fn window_excluded_from_capture(hwnd: isize) -> Option<bool> {
    win32::capture_excluded(hwnd)
}

pub(crate) fn idle_time() -> Option<Duration> {
    win32::idle_time()
}

pub(crate) fn init_process() {
    // Without this, Windows scales coordinates on high-DPI displays and
    // clicks land in the wrong place.
    let _ = enigo::set_dpi_awareness();
}

pub(crate) fn shared() -> Arc<dyn Desktop> {
    static DESKTOP: OnceLock<Arc<dyn Desktop>> = OnceLock::new();
    DESKTOP
        .get_or_init(|| {
            watch_stop_shortcut();
            Arc::new(PlatformDesktop { geometry: Mutex::new(None), last_input: Mutex::new(None) })
        })
        .clone()
}

fn watch_stop_shortcut() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_ESCAPE, VK_MENU};
    let _ = thread::Builder::new().name("kairos-stop-shortcut".to_owned()).spawn(|| {
        let mut was_down = false;
        loop {
            let down = win32::key_down(VK_CONTROL)
                && win32::key_down(VK_MENU)
                && win32::key_down(VK_ESCAPE);
            if down && !was_down {
                STOP_PRESSES.fetch_add(1, Ordering::SeqCst);
            }
            was_down = down;
            thread::sleep(Duration::from_millis(80));
        }
    });
}

fn failed(error: impl Display) -> DesktopError {
    DesktopError::Failed(error.to_string())
}

fn primary_monitor() -> Result<xcap::Monitor, DesktopError> {
    let monitors =
        xcap::Monitor::all().map_err(|e| failed(format!("cannot list displays: {e}")))?;
    let primary = monitors.iter().position(|m| m.is_primary().unwrap_or(false)).unwrap_or(0);
    monitors.into_iter().nth(primary).ok_or_else(|| failed("no display found"))
}

impl PlatformDesktop {
    fn capture(&self) -> Result<(RgbaImage, Geometry), DesktopError> {
        let monitor = primary_monitor()?;
        let image = monitor
            .capture_image()
            .map_err(|e| failed(format!("cannot capture the screen; it may be locked: {e}")))?;
        let origin = (monitor.x().unwrap_or(0), monitor.y().unwrap_or(0));
        let geometry = Geometry::new(origin, image.dimensions());
        *self.geometry.lock().unwrap_or_else(PoisonError::into_inner) = Some(geometry);
        Ok((image, geometry))
    }

    fn geometry(&self) -> Result<Geometry, DesktopError> {
        if let Some(geometry) = *self.geometry.lock().unwrap_or_else(PoisonError::into_inner) {
            return Ok(geometry);
        }
        let monitor = primary_monitor()?;
        let size = (monitor.width().map_err(failed)?, monitor.height().map_err(failed)?);
        Ok(Geometry::new((monitor.x().unwrap_or(0), monitor.y().unwrap_or(0)), size))
    }

    fn mark_input(&self) {
        *self.last_input.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }
}

impl Desktop for PlatformDesktop {
    fn platform(&self) -> &'static str {
        "Windows"
    }

    fn support(&self) -> Support {
        Support::Ready
    }

    fn screenshot(&self) -> Result<Screenshot, DesktopError> {
        let (image, geometry) = self.capture()?;
        encode(&image, geometry.shot)
    }

    fn zoom(&self, region: [i64; 4]) -> Result<Screenshot, DesktopError> {
        let (image, geometry) = self.capture()?;
        let (x, y, w, h) = geometry.region_to_physical(region).map_err(DesktopError::Invalid)?;
        let cropped = image::imageops::crop_imm(&image, x, y, w, h).to_image();
        // Show the region as large as a screenshot, but never enlarged.
        let scale = 1f64
            .min(f64::from(geometry.shot.0) / f64::from(w))
            .min(f64::from(geometry.shot.1) / f64::from(h));
        let size = (
            ((f64::from(w) * scale).round() as u32).max(1),
            ((f64::from(h) * scale).round() as u32).max(1),
        );
        encode(&cropped, size)
    }

    fn perform(&self, action: &Action) -> Result<String, DesktopError> {
        let geometry = self.geometry()?;
        let point = |p| geometry.to_physical(p).map_err(DesktopError::Invalid);
        let mut enigo = Enigo::new(&Settings::default())
            .map_err(|e| failed(format!("cannot send input: {e}")))?;

        let result = match action {
            Action::Click { button, count, at, modifiers } => {
                if let Some(at) = at {
                    let (x, y) = point(*at)?;
                    enigo.move_mouse(x, y, Coordinate::Abs).map_err(failed)?;
                }
                with_modifiers(&mut enigo, modifiers, |enigo| {
                    for _ in 0..*count {
                        enigo.button(mouse_button(*button), Direction::Click).map_err(failed)?;
                    }
                    Ok(())
                })?;
                "OK".to_owned()
            }
            Action::Drag { from, to, modifiers } => {
                let (fx, fy) = point(*from)?;
                let (tx, ty) = point(*to)?;
                enigo.move_mouse(fx, fy, Coordinate::Abs).map_err(failed)?;
                with_modifiers(&mut enigo, modifiers, |enigo| {
                    enigo.button(Button::Left, Direction::Press).map_err(failed)?;
                    let steps = 12;
                    for step in 1..=steps {
                        thread::sleep(Duration::from_millis(15));
                        let x = fx + (tx - fx) * step / steps;
                        let y = fy + (ty - fy) * step / steps;
                        enigo.move_mouse(x, y, Coordinate::Abs).map_err(failed)?;
                    }
                    enigo.button(Button::Left, Direction::Release).map_err(failed)
                })?;
                "OK".to_owned()
            }
            Action::MouseMove { to } => {
                let (x, y) = point(*to)?;
                enigo.move_mouse(x, y, Coordinate::Abs).map_err(failed)?;
                "OK".to_owned()
            }
            Action::MouseDown => {
                enigo.button(Button::Left, Direction::Press).map_err(failed)?;
                "OK".to_owned()
            }
            Action::MouseUp => {
                enigo.button(Button::Left, Direction::Release).map_err(failed)?;
                "OK".to_owned()
            }
            Action::CursorPosition => {
                let location = enigo.location().map_err(failed)?;
                return Ok(match geometry.to_shot(location) {
                    Some((x, y)) => format!("X={x}, Y={y}"),
                    None => "The cursor is on another display.".to_owned(),
                });
            }
            Action::Scroll { direction, amount, at, modifiers } => {
                if let Some(at) = at {
                    let (x, y) = point(*at)?;
                    enigo.move_mouse(x, y, Coordinate::Abs).map_err(failed)?;
                }
                let amount = *amount as i32;
                let (length, axis) = match direction {
                    ScrollDirection::Up => (-amount, Axis::Vertical),
                    ScrollDirection::Down => (amount, Axis::Vertical),
                    ScrollDirection::Left => (-amount, Axis::Horizontal),
                    ScrollDirection::Right => (amount, Axis::Horizontal),
                };
                with_modifiers(&mut enigo, modifiers, |enigo| {
                    enigo.scroll(length, axis).map_err(failed)
                })?;
                "OK".to_owned()
            }
            Action::Type { text } => {
                enigo.text(text).map_err(failed)?;
                "OK".to_owned()
            }
            Action::Key { combo, repeat } => {
                for _ in 0..*repeat {
                    press_combo(&mut enigo, combo, None)?;
                }
                "OK".to_owned()
            }
            Action::HoldKey { combo, duration } => {
                press_combo(&mut enigo, combo, Some(*duration))?;
                "OK".to_owned()
            }
            Action::Screenshot | Action::Zoom { .. } | Action::Wait { .. } => {
                return Err(DesktopError::Invalid("not an input action".to_owned()));
            }
        };
        self.mark_input();
        Ok(result)
    }

    fn ui_elements(&self, limit: usize) -> Result<String, DesktopError> {
        use uiautomation::{UIAutomation, types::Handle};

        let geometry = self.geometry()?;
        let hwnd = win32::foreground_window();
        if hwnd.is_invalid() {
            return Err(failed("no window is in front"));
        }
        let title = win32::window_title(hwnd).unwrap_or_default();
        let automation = UIAutomation::new()
            .map_err(|e| failed(format!("UI Automation is unavailable: {e}")))?;
        let root = automation.element_from_handle(Handle::from(hwnd)).map_err(failed)?;
        let walker = automation.get_control_view_walker().map_err(failed)?;

        let mut lines = Vec::new();
        let mut queue = VecDeque::from([(root, 0usize)]);
        let mut visited = 0;
        while let Some((element, depth)) = queue.pop_front() {
            visited += 1;
            if visited > MAX_UI_NODES || lines.len() >= limit {
                break;
            }
            if let Some(line) = describe_element(&element, &geometry) {
                lines.push(line);
            }
            if depth < MAX_UI_DEPTH {
                let mut child = walker.get_first_child(&element).ok();
                while let Some(current) = child {
                    child = walker.get_next_sibling(&current).ok();
                    queue.push_back((current, depth + 1));
                }
            }
        }

        let mut out = format!(
            "Window: \"{title}\"\nControls ({} found; positions are screenshot pixels, click the given point):\n",
            lines.len()
        );
        if lines.is_empty() {
            out.push_str("(no controls exposed through UI Automation; use a screenshot instead)\n");
        }
        for line in lines {
            out.push_str(&line);
            out.push('\n');
        }
        Ok(out)
    }

    fn element_at(&self, at: Option<(i64, i64)>) -> Option<crate::Element> {
        use uiautomation::{UIAutomation, types::Point};

        let (x, y) = match at {
            Some(point) => self.geometry().ok()?.to_physical(point).ok()?,
            None => {
                let enigo = Enigo::new(&Settings::default()).ok()?;
                enigo.location().ok()?
            }
        };
        let automation = UIAutomation::new().ok()?;
        let element = automation.element_from_point(Point::new(x, y)).ok()?;
        let control = element.get_control_type().map(|c| format!("{c:?}")).unwrap_or_default();
        let name: String =
            element.get_name().unwrap_or_default().trim().chars().take(120).collect();
        let id = element.get_automation_id().unwrap_or_default();
        Some(crate::Element { name, control, id })
    }

    fn foreground_window(&self) -> Option<String> {
        let hwnd = win32::foreground_window();
        if hwnd.is_invalid() { None } else { win32::window_title(hwnd) }
    }

    fn user_active(&self) -> bool {
        let Some(idle) = win32::idle_time() else { return false };
        let ours = self
            .last_input
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map_or(Duration::MAX, |t| t.elapsed());
        idle < USER_ACTIVE_WINDOW && idle + OWN_INPUT_TOLERANCE < ours
    }

    fn voice_typing(&self) -> Result<(), DesktopError> {
        if win32::foreground_process() != Some(std::process::id()) {
            return Err(DesktopError::Invalid(
                "the Kairos window is not in front, so voice typing was not opened".to_owned(),
            ));
        }
        let mut enigo = Enigo::new(&Settings::default())
            .map_err(|e| failed(format!("cannot send input: {e}")))?;
        // Raw virtual-key code, so the chord does not depend on the keyboard layout.
        const VK_H: u32 = 0x48;
        with_modifiers(&mut enigo, &[Modifier::Super], |enigo| {
            enigo.key(enigo::Key::Other(VK_H), Direction::Click).map_err(failed)
        })?;
        self.mark_input();
        Ok(())
    }

    fn stop_presses(&self) -> u64 {
        STOP_PRESSES.load(Ordering::SeqCst)
    }
}

fn describe_element(element: &uiautomation::UIElement, geometry: &Geometry) -> Option<String> {
    use uiautomation::types::ControlType::*;

    let control = element.get_control_type().ok()?;
    if !matches!(
        control,
        Button
            | CheckBox
            | ComboBox
            | Edit
            | Hyperlink
            | ListItem
            | MenuItem
            | RadioButton
            | Slider
            | Spinner
            | TabItem
            | TreeItem
            | SplitButton
            | DataItem
            | Document
    ) {
        return None;
    }
    if element.is_offscreen().unwrap_or(false) {
        return None;
    }
    let rect = element.get_bounding_rectangle().ok()?;
    let (width, height) = (rect.get_width(), rect.get_height());
    if width <= 0 || height <= 0 {
        return None;
    }
    let (x, y) = geometry.to_shot((rect.get_left() + width / 2, rect.get_top() + height / 2))?;
    let name: String = element.get_name().unwrap_or_default().trim().chars().take(80).collect();
    let id = element.get_automation_id().unwrap_or_default();
    let id = if id.is_empty() { String::new() } else { format!(" id={id}") };
    let disabled = if element.is_enabled().unwrap_or(true) { "" } else { " [disabled]" };
    Some(format!("- {control:?} \"{name}\" at ({x}, {y}){id}{disabled}"))
}

fn mouse_button(button: MouseButton) -> Button {
    match button {
        MouseButton::Left => Button::Left,
        MouseButton::Right => Button::Right,
        MouseButton::Middle => Button::Middle,
    }
}

fn modifier_key(modifier: Modifier) -> enigo::Key {
    match modifier {
        Modifier::Ctrl => enigo::Key::Control,
        Modifier::Alt => enigo::Key::Alt,
        Modifier::Shift => enigo::Key::Shift,
        Modifier::Super => enigo::Key::Meta,
    }
}

fn enigo_key(key: Key) -> enigo::Key {
    use enigo::Key as E;
    match key {
        Key::Char(c) => E::Unicode(c),
        Key::Named(named) => match named {
            NamedKey::Return => E::Return,
            NamedKey::Tab => E::Tab,
            NamedKey::Space => E::Space,
            NamedKey::Escape => E::Escape,
            NamedKey::Backspace => E::Backspace,
            NamedKey::Delete => E::Delete,
            NamedKey::Insert => E::Insert,
            NamedKey::Home => E::Home,
            NamedKey::End => E::End,
            NamedKey::PageUp => E::PageUp,
            NamedKey::PageDown => E::PageDown,
            NamedKey::Up => E::UpArrow,
            NamedKey::Down => E::DownArrow,
            NamedKey::Left => E::LeftArrow,
            NamedKey::Right => E::RightArrow,
            NamedKey::CapsLock => E::CapsLock,
            NamedKey::PrintScreen => E::PrintScr,
            NamedKey::Menu => E::Apps,
            NamedKey::NumLock => E::Numlock,
            NamedKey::F(n) => match n {
                1 => E::F1,
                2 => E::F2,
                3 => E::F3,
                4 => E::F4,
                5 => E::F5,
                6 => E::F6,
                7 => E::F7,
                8 => E::F8,
                9 => E::F9,
                10 => E::F10,
                11 => E::F11,
                12 => E::F12,
                13 => E::F13,
                14 => E::F14,
                15 => E::F15,
                16 => E::F16,
                17 => E::F17,
                18 => E::F18,
                19 => E::F19,
                20 => E::F20,
                21 => E::F21,
                22 => E::F22,
                23 => E::F23,
                _ => E::F24,
            },
        },
    }
}

/// Holds `modifiers` down while `f` runs, releasing them even if it fails.
fn with_modifiers(
    enigo: &mut Enigo,
    modifiers: &[Modifier],
    f: impl FnOnce(&mut Enigo) -> Result<(), DesktopError>,
) -> Result<(), DesktopError> {
    let mut pressed = Vec::new();
    let mut result = Ok(());
    for modifier in modifiers {
        match enigo.key(modifier_key(*modifier), Direction::Press) {
            Ok(()) => pressed.push(*modifier),
            Err(error) => {
                result = Err(failed(error));
                break;
            }
        }
    }
    if result.is_ok() {
        result = f(enigo);
    }
    for modifier in pressed.into_iter().rev() {
        let _ = enigo.key(modifier_key(modifier), Direction::Release);
    }
    result
}

/// Presses a combination; with `hold`, keeps it down for that long,
/// stopping early if the emergency shortcut is pressed.
fn press_combo(
    enigo: &mut Enigo,
    combo: &KeyCombo,
    hold: Option<Duration>,
) -> Result<(), DesktopError> {
    with_modifiers(enigo, &combo.modifiers, |enigo| {
        let Some(key) = combo.key else {
            if let Some(duration) = hold {
                sleep_unless_stopped(duration);
            }
            return Ok(());
        };
        match hold {
            None => enigo.key(enigo_key(key), Direction::Click).map_err(failed),
            Some(duration) => {
                enigo.key(enigo_key(key), Direction::Press).map_err(failed)?;
                sleep_unless_stopped(duration);
                enigo.key(enigo_key(key), Direction::Release).map_err(failed)
            }
        }
    })
}

fn sleep_unless_stopped(duration: Duration) {
    let start = Instant::now();
    let presses = STOP_PRESSES.load(Ordering::SeqCst);
    while start.elapsed() < duration && STOP_PRESSES.load(Ordering::SeqCst) == presses {
        thread::sleep(Duration::from_millis(50).min(duration.saturating_sub(start.elapsed())));
    }
}

/// The few Win32 calls the crates above do not cover.
#[allow(unsafe_code)]
mod win32 {
    use std::time::Duration;

    use windows::Win32::{
        Foundation::HWND,
        System::SystemInformation::GetTickCount,
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, GetLastInputInfo, LASTINPUTINFO, VIRTUAL_KEY,
            },
            WindowsAndMessaging::{
                GetForegroundWindow, GetWindowDisplayAffinity, GetWindowTextW,
                GetWindowThreadProcessId, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
                WDA_NONE, WINDOW_DISPLAY_AFFINITY,
            },
        },
    };

    fn handle(raw: isize) -> HWND {
        HWND(raw as *mut std::ffi::c_void)
    }

    /// Keeps a window of this process out of screenshots and screen recordings
    /// (`exclude`), or lets it appear again.
    pub fn set_capture_excluded(raw: isize, exclude: bool) -> Result<(), String> {
        let affinity = if exclude { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
        // SAFETY: the call only reads the handle; a stale or foreign handle makes it fail.
        unsafe { SetWindowDisplayAffinity(handle(raw), affinity) }.map_err(|e| e.to_string())
    }

    pub fn capture_excluded(raw: isize) -> Option<bool> {
        let mut affinity = 0u32;
        // SAFETY: `affinity` is a valid location for the result.
        unsafe { GetWindowDisplayAffinity(handle(raw), &mut affinity) }.ok()?;
        Some(WINDOW_DISPLAY_AFFINITY(affinity) == WDA_EXCLUDEFROMCAPTURE)
    }

    pub fn key_down(key: VIRTUAL_KEY) -> bool {
        // SAFETY: GetAsyncKeyState only reads the global key state.
        let state = unsafe { GetAsyncKeyState(i32::from(key.0)) };
        (state as u16 & 0x8000) != 0
    }

    /// Time since the last mouse or keyboard input from anyone.
    pub fn idle_time() -> Option<Duration> {
        let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: `info` is a properly sized, initialized LASTINPUTINFO.
        let ok = unsafe { GetLastInputInfo(&mut info) }.as_bool();
        if !ok {
            return None;
        }
        // SAFETY: GetTickCount has no preconditions.
        let now = unsafe { GetTickCount() };
        Some(Duration::from_millis(u64::from(now.wrapping_sub(info.dwTime))))
    }

    pub fn foreground_window() -> HWND {
        // SAFETY: GetForegroundWindow has no preconditions.
        unsafe { GetForegroundWindow() }
    }

    /// Id of the process that owns the window in front.
    pub fn foreground_process() -> Option<u32> {
        let hwnd = foreground_window();
        if hwnd.is_invalid() {
            return None;
        }
        let mut process = 0u32;
        // SAFETY: `process` is a valid location for the result.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process)) };
        (process != 0).then_some(process)
    }

    pub fn window_title(hwnd: HWND) -> Option<String> {
        let mut buffer = [0u16; 512];
        // SAFETY: the buffer is valid for its whole length.
        let length = unsafe { GetWindowTextW(hwnd, &mut buffer) };
        (length > 0).then(|| String::from_utf16_lossy(&buffer[..length as usize]))
    }
}
