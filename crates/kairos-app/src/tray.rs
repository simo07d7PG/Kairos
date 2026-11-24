//! The tray icon: its menu, and an icon and tooltip that follow what the
//! tasks are doing (idle, working, needs the user).

use kairos_server::Counts;
use tauri::{
    AppHandle,
    image::Image,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent},
};

use crate::shell::Shell;

pub const TRAY_ID: &str = "kairos";
const OPEN: &str = "open";
const NEW_CHAT: &str = "new";
const QUIT: &str = "quit";

/// What the icon says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Working,
    NeedsUser,
}

impl State {
    pub fn of(counts: Counts) -> Self {
        if counts.waiting > 0 {
            Self::NeedsUser
        } else if counts.running > 0 {
            Self::Working
        } else {
            Self::Idle
        }
    }

    fn dot(self) -> Option<[u8; 3]> {
        match self {
            Self::Idle => None,
            Self::Working => Some([0x2f, 0x80, 0xed]),
            Self::NeedsUser => Some([0xe5, 0x48, 0x4d]),
        }
    }
}

/// The line in the menu and the tooltip for the current counts.
pub fn describe(counts: Counts) -> (String, String) {
    match (counts.running, counts.waiting) {
        (0, 0) => ("실행 중인 업무 없음".to_owned(), "Kairos — 대기 중".to_owned()),
        (running, 0) => {
            (format!("진행 중 {running}개"), format!("Kairos — 업무 {running}개 진행 중"))
        }
        (0, waiting) => {
            (format!("확인 필요 {waiting}개"), format!("Kairos — 확인이 필요한 업무 {waiting}개"))
        }
        (running, waiting) => (
            format!("진행 중 {running}개 · 확인 필요 {waiting}개"),
            format!("Kairos — 확인이 필요한 업무 {waiting}개, 진행 중 {running}개"),
        ),
    }
}

/// The base icon with a colored dot in its lower right corner for `state`.
pub fn icon_for(base: &Image<'_>, state: State) -> Image<'static> {
    let (width, height) = (base.width(), base.height());
    let mut rgba = base.rgba().to_vec();
    if let Some([r, g, b]) = state.dot() {
        draw_dot(&mut rgba, width, height, [r, g, b]);
    }
    Image::new_owned(rgba, width, height)
}

/// A filled circle with a light ring so it shows on dark and light taskbars.
fn draw_dot(rgba: &mut [u8], width: u32, height: u32, color: [u8; 3]) {
    let size = width.min(height) as f32;
    let radius = size * 0.28;
    let ring = (size * 0.06).max(1.0);
    let (cx, cy) = (width as f32 - radius - ring, height as f32 - radius - ring);
    for y in 0..height {
        for x in 0..width {
            let distance = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            let paint = if distance <= radius {
                Some(color)
            } else if distance <= radius + ring {
                Some([0xff, 0xff, 0xff])
            } else {
                None
            };
            if let Some([r, g, b]) = paint {
                let at = ((y * width + x) * 4) as usize;
                rgba[at..at + 4].copy_from_slice(&[r, g, b, 0xff]);
            }
        }
    }
}

/// The pieces that change while the app runs.
pub struct Tray {
    icon: TrayIcon,
    status: MenuItem<tauri::Wry>,
    base: Image<'static>,
}

impl Tray {
    /// Builds the tray icon, or says why it cannot (no notification area, no
    /// icon). The app then keeps its window instead of hiding it.
    pub fn build(app: &AppHandle, shell: &std::sync::Arc<Shell>) -> Result<Self, String> {
        let base = app
            .default_window_icon()
            .map(|icon| Image::new_owned(icon.rgba().to_vec(), icon.width(), icon.height()))
            .ok_or("the app has no icon")?;
        let error = |e: tauri::Error| e.to_string();
        let open = MenuItem::with_id(app, OPEN, "열기", true, None::<&str>).map_err(error)?;
        let new_chat =
            MenuItem::with_id(app, NEW_CHAT, "새 대화", true, None::<&str>).map_err(error)?;
        let status =
            MenuItem::with_id(app, "status", describe(Counts::default()).0, false, None::<&str>)
                .map_err(error)?;
        let quit = MenuItem::with_id(app, QUIT, "종료", true, None::<&str>).map_err(error)?;
        let menu = Menu::with_items(
            app,
            &[
                &open,
                &new_chat,
                &PredefinedMenuItem::separator(app).map_err(error)?,
                &status,
                &PredefinedMenuItem::separator(app).map_err(error)?,
                &quit,
            ],
        )
        .map_err(error)?;
        let on_menu = shell.clone();
        let on_click = shell.clone();
        let icon = TrayIconBuilder::with_id(TRAY_ID)
            .icon(icon_for(&base, State::Idle))
            .tooltip(describe(Counts::default()).1)
            .menu(&menu)
            .show_menu_on_left_click(false)
            .on_menu_event(move |_app, event| match event.id().as_ref() {
                OPEN => on_menu.show_main(),
                NEW_CHAT => on_menu.new_conversation(),
                QUIT => on_menu.quit_now(),
                _ => {}
            })
            .on_tray_icon_event(move |_tray, event| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    on_click.show_main();
                }
            })
            .build(app)
            .map_err(error)?;
        Ok(Self { icon, status, base })
    }

    /// Updates the icon, the tooltip and the menu line.
    pub fn show(&self, counts: Counts) {
        let (line, tooltip) = describe(counts);
        let _ = self.status.set_text(line);
        let _ = self.icon.set_tooltip(Some(tooltip));
        let _ = self.icon.set_icon(Some(icon_for(&self.base, State::of(counts))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_follows_the_counts() {
        assert_eq!(State::of(Counts::default()), State::Idle);
        assert_eq!(State::of(Counts { running: 2, waiting: 0 }), State::Working);
        assert_eq!(State::of(Counts { running: 2, waiting: 1 }), State::NeedsUser);
        assert_eq!(State::of(Counts { running: 0, waiting: 1 }), State::NeedsUser);
    }

    #[test]
    fn the_menu_line_says_how_many_tasks_are_running_and_waiting() {
        assert_eq!(describe(Counts::default()).0, "실행 중인 업무 없음");
        assert_eq!(describe(Counts { running: 2, waiting: 0 }).0, "진행 중 2개");
        assert_eq!(describe(Counts { running: 0, waiting: 3 }).0, "확인 필요 3개");
        assert_eq!(describe(Counts { running: 1, waiting: 1 }).0, "진행 중 1개 · 확인 필요 1개");
        assert!(describe(Counts { running: 1, waiting: 1 }).1.contains("확인이 필요한"));
    }

    #[test]
    fn a_dot_is_drawn_only_when_something_is_going_on() {
        let base = Image::new_owned(vec![0x20; 32 * 32 * 4], 32, 32);
        assert_eq!(icon_for(&base, State::Idle).rgba(), base.rgba());
        let working = icon_for(&base, State::Working);
        let urgent = icon_for(&base, State::NeedsUser);
        assert_ne!(working.rgba(), base.rgba());
        assert_ne!(working.rgba(), urgent.rgba());
        // The dot sits in the lower right and leaves the upper left alone.
        let pixel = |image: &Image<'_>, x: u32, y: u32| {
            let at = ((y * 32 + x) * 4) as usize;
            image.rgba()[at..at + 4].to_vec()
        };
        assert_eq!(pixel(&working, 2, 2), pixel(&base, 2, 2));
        assert_eq!(pixel(&working, 24, 24), vec![0x2f, 0x80, 0xed, 0xff]);
        assert_eq!(pixel(&urgent, 24, 24), vec![0xe5, 0x48, 0x4d, 0xff]);
    }
}
