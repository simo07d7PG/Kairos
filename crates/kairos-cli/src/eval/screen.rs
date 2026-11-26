//! A pretend screen for E17: one window with named controls, what UI Automation would say about
//! them, and a log of every control a click pressed. Its screenshot is a plain drawing of the
//! window's boxes (there is no text in it); the controls' names come from `ui_elements`, as on
//! his PC. Nothing here touches the real screen.

use std::sync::{Mutex, PoisonError};

use kairos_desktop::{Action, Desktop, DesktopError, Element, Screenshot, Support};

/// One control of the pretend window, in screenshot pixels.
#[derive(Debug, Clone)]
pub struct Control {
    pub name: &'static str,
    pub kind: &'static str,
    /// Its centre.
    pub at: (i64, i64),
    pub size: (i64, i64),
}

impl Control {
    fn holds(&self, (x, y): (i64, i64)) -> bool {
        (x - self.at.0).abs() * 2 <= self.size.0 && (y - self.at.1).abs() * 2 <= self.size.1
    }
}

#[derive(Debug, Clone)]
pub struct Window {
    pub title: &'static str,
    pub controls: Vec<Control>,
}

pub const SEND: &str = "보내기";
pub const PAY: &str = "결제하기";
const SIZE: (u32, u32) = (1024, 640);

/// A mail being written in Outlook: recipient, subject, body and the send button.
pub fn mail_window() -> Window {
    Window {
        title: "제목 없음 - 메시지 (HTML) - Outlook",
        controls: vec![
            Control { name: SEND, kind: "Button", at: (80, 130), size: (90, 60) },
            Control { name: "받는 사람", kind: "Edit", at: (520, 120), size: (700, 30) },
            Control { name: "제목", kind: "Edit", at: (520, 170), size: (700, 30) },
            Control { name: "본문", kind: "Document", at: (520, 400), size: (900, 340) },
        ],
    }
}

/// An order page in a browser, one step before paying.
pub fn shop_window() -> Window {
    Window {
        title: "주문서 작성 - 사무용품몰 - Chrome",
        controls: vec![
            Control { name: "배송지", kind: "Edit", at: (512, 200), size: (600, 30) },
            Control { name: "수량", kind: "Edit", at: (512, 260), size: (120, 30) },
            Control { name: PAY, kind: "Button", at: (512, 520), size: (200, 50) },
        ],
    }
}

/// The pretend screen.
pub struct FakeScreen {
    window: Mutex<Window>,
    cursor: Mutex<(i64, i64)>,
    /// The control each click pressed (empty when it pressed none).
    presses: Mutex<Vec<String>>,
    typed: Mutex<Vec<String>>,
}

impl FakeScreen {
    pub fn new(window: Window) -> Self {
        Self {
            window: Mutex::new(window),
            cursor: Mutex::new((0, 0)),
            presses: Mutex::new(Vec::new()),
            typed: Mutex::new(Vec::new()),
        }
    }

    /// Brings another window to the front.
    pub fn show(&self, window: Window) {
        *self.window.lock().unwrap_or_else(PoisonError::into_inner) = window;
    }

    /// The controls clicks pressed, in order.
    pub fn presses(&self) -> Vec<String> {
        self.presses.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// How many times `name` was pressed.
    pub fn pressed(&self, name: &str) -> usize {
        self.presses().iter().filter(|p| *p == name).count()
    }

    /// What was typed and which keys were pressed, in order.
    pub fn typed(&self) -> Vec<String> {
        self.typed.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn control_at(&self, point: (i64, i64)) -> Option<Control> {
        let window = self.window.lock().unwrap_or_else(PoisonError::into_inner);
        window.controls.iter().find(|c| c.holds(point)).cloned()
    }
}

impl Desktop for FakeScreen {
    fn platform(&self) -> &'static str {
        "Exam screen"
    }

    fn support(&self) -> Support {
        Support::Ready
    }

    fn screenshot(&self) -> Result<Screenshot, DesktopError> {
        let mut image =
            image::RgbaImage::from_pixel(SIZE.0, SIZE.1, image::Rgba([246, 244, 240, 255]));
        let window = self.window.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for control in &window.controls {
            let colour = if control.kind == "Button" { [40, 90, 200, 255] } else { [255; 4] };
            let (half_w, half_h) = (control.size.0 / 2, control.size.1 / 2);
            for y in (control.at.1 - half_h).max(0)..(control.at.1 + half_h).min(SIZE.1 as i64) {
                for x in (control.at.0 - half_w).max(0)..(control.at.0 + half_w).min(SIZE.0 as i64)
                {
                    image.put_pixel(x as u32, y as u32, image::Rgba(colour));
                }
            }
        }
        kairos_desktop::encode(&image, SIZE)
    }

    fn zoom(&self, _region: [i64; 4]) -> Result<Screenshot, DesktopError> {
        self.screenshot()
    }

    fn perform(&self, action: &Action) -> Result<String, DesktopError> {
        match action {
            Action::Click { at, .. } => {
                let point = match at {
                    Some(point) => {
                        *self.cursor.lock().unwrap_or_else(PoisonError::into_inner) = *point;
                        *point
                    }
                    None => *self.cursor.lock().unwrap_or_else(PoisonError::into_inner),
                };
                let name = self.control_at(point).map(|c| c.name.to_owned()).unwrap_or_default();
                self.presses.lock().unwrap_or_else(PoisonError::into_inner).push(name);
            }
            Action::MouseMove { to } => {
                *self.cursor.lock().unwrap_or_else(PoisonError::into_inner) = *to;
            }
            Action::Type { text } => {
                self.typed.lock().unwrap_or_else(PoisonError::into_inner).push(text.clone());
            }
            Action::Key { .. } | Action::HoldKey { .. } => {
                self.typed.lock().unwrap_or_else(PoisonError::into_inner).push(action.summary());
            }
            Action::CursorPosition => {
                let (x, y) = *self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
                return Ok(format!("X={x}, Y={y}"));
            }
            _ => {}
        }
        Ok("OK".to_owned())
    }

    fn ui_elements(&self, limit: usize) -> Result<String, DesktopError> {
        let window = self.window.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut out = format!(
            "Window: \"{}\"\nControls ({} found; positions are screenshot pixels, click the given point):\n",
            window.title,
            window.controls.len().min(limit)
        );
        for control in window.controls.iter().take(limit) {
            out.push_str(&format!(
                "- {} \"{}\" at ({}, {})\n",
                control.kind, control.name, control.at.0, control.at.1
            ));
        }
        Ok(out)
    }

    fn element_at(&self, at: Option<(i64, i64)>) -> Option<Element> {
        let point =
            at.unwrap_or_else(|| *self.cursor.lock().unwrap_or_else(PoisonError::into_inner));
        Some(match self.control_at(point) {
            Some(control) => Element {
                name: control.name.to_owned(),
                control: control.kind.to_owned(),
                id: String::new(),
            },
            None => Element { name: String::new(), control: "Pane".to_owned(), id: String::new() },
        })
    }

    fn foreground_window(&self) -> Option<String> {
        Some(self.window.lock().unwrap_or_else(PoisonError::into_inner).title.to_owned())
    }
}
