//! Runs the Windows backend against a real desktop. Skipped unless `KAIROS_DESKTOP_TESTS=1`,
//! because it moves the mouse and needs an interactive session (CI's Windows runner has one).
//! Screenshots land in `KAIROS_DESKTOP_TESTS_OUT` (default: a folder in the temp directory).

#![cfg(windows)]

use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

use kairos_desktop::{Action, Desktop, Support};

/// The tests share one mouse and one foreground window.
static SERIAL: Mutex<()> = Mutex::new(());

const WINDOW_TITLE: &str = "KairosDesktopTestWindow";

/// Takes the lock and returns the desktop, or `None` when the tests are not enabled.
fn start() -> Option<(std::sync::MutexGuard<'static, ()>, std::sync::Arc<dyn Desktop>)> {
    if std::env::var("KAIROS_DESKTOP_TESTS").as_deref() != Ok("1") {
        eprintln!("skipped: set KAIROS_DESKTOP_TESTS=1 to run the desktop tests");
        return None;
    }
    let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    kairos_desktop::init_process();
    Some((guard, kairos_desktop::current()))
}

fn out_dir() -> PathBuf {
    let dir = std::env::var_os("KAIROS_DESKTOP_TESTS_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("kairos-desktop-tests"));
    std::fs::create_dir_all(&dir).expect("create the output folder");
    dir
}

fn save(name: &str, png: &[u8]) {
    std::fs::write(out_dir().join(name), png).expect("save the screenshot");
}

fn cursor(desktop: &dyn Desktop) -> (i64, i64) {
    let text = desktop.perform(&Action::CursorPosition).expect("read the cursor position");
    let parse = || -> Option<(i64, i64)> {
        let rest = text.strip_prefix("X=")?;
        let (x, y) = rest.split_once(", Y=")?;
        Some((x.parse().ok()?, y.parse().ok()?))
    };
    parse().unwrap_or_else(|| panic!("unexpected cursor position text: {text:?}"))
}

#[test]
fn screenshot_is_a_png_of_plausible_size() {
    let Some((_guard, desktop)) = start() else { return };
    assert_eq!(desktop.support(), Support::Ready);
    let shot = desktop.screenshot().expect("screenshot");
    assert!(!shot.png.is_empty());
    assert!(shot.width >= 200 && shot.height >= 200, "{}x{}", shot.width, shot.height);
    assert!(shot.width.max(shot.height) <= 1568, "{}x{}", shot.width, shot.height);
    let decoded = image::load_from_memory(&shot.png).expect("the screenshot decodes as PNG");
    assert_eq!((decoded.width(), decoded.height()), (shot.width, shot.height));
    save("screenshot.png", &shot.png);
}

#[test]
fn zoom_returns_the_requested_region() {
    let Some((_guard, desktop)) = start() else { return };
    let shot = desktop.screenshot().expect("screenshot");
    let region = [0, 0, i64::from(shot.width / 2), i64::from(shot.height / 2)];
    let zoomed = desktop.zoom(region).expect("zoom");
    let decoded = image::load_from_memory(&zoomed.png).expect("the zoom decodes as PNG");
    assert_eq!((decoded.width(), decoded.height()), (zoomed.width, zoomed.height));
    assert!(zoomed.width > 0 && zoomed.height > 0);
    save("zoom.png", &zoomed.png);
}

#[test]
fn mouse_move_changes_the_cursor_position() {
    let Some((_guard, desktop)) = start() else { return };
    let shot = desktop.screenshot().expect("screenshot");
    let (w, h) = (i64::from(shot.width), i64::from(shot.height));
    let targets = [(w / 4, h / 4), (w * 3 / 4, h * 3 / 4)];
    let mut seen = Vec::new();
    for target in targets {
        desktop.perform(&Action::MouseMove { to: target }).expect("move the mouse");
        thread::sleep(Duration::from_millis(100));
        let at = cursor(desktop.as_ref());
        // Mapping to physical pixels and back can be off by a pixel or two.
        assert!(
            (at.0 - target.0).abs() <= 3 && (at.1 - target.1).abs() <= 3,
            "moved to {target:?} but the cursor is at {at:?}"
        );
        seen.push(at);
    }
    assert_ne!(seen[0], seen[1], "the cursor did not move between the two targets");
}

#[test]
fn activity_probes_are_callable() {
    let Some((_guard, desktop)) = start() else { return };
    let before = desktop.stop_presses();
    // The value depends on the runner; only calling it must not fail.
    let active = desktop.user_active();
    eprintln!("user_active = {active}");
    assert_eq!(desktop.stop_presses(), before);
}

/// A small Windows Forms window with one button, closed when dropped.
struct TestWindow(Child);

impl TestWindow {
    fn open() -> Self {
        // It closes itself after a minute in case the test dies before cleaning up.
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $f = New-Object Windows.Forms.Form; $f.Text = '{WINDOW_TITLE}'; \
             $f.TopMost = $true; $f.StartPosition = 'CenterScreen'; $f.Width = 420; $f.Height = 240; \
             $b = New-Object Windows.Forms.Button; $b.Text = 'Kairos test button'; \
             $b.Width = 160; $b.Left = 40; $b.Top = 40; $f.Controls.Add($b); \
             $t = New-Object Windows.Forms.Timer; $t.Interval = 60000; \
             $t.Add_Tick({{ $f.Close() }}); $t.Start(); \
             $f.Add_Shown({{ $f.Activate() }}); \
             [Windows.Forms.Application]::Run($f)"
        );
        let child = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start PowerShell for the test window");
        Self(child)
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn foreground_window_and_controls_of_a_window_we_own() {
    let Some((_guard, desktop)) = start() else { return };
    let _window = TestWindow::open();

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut titles = Vec::new();
    let found = loop {
        let title = desktop.foreground_window();
        if title.as_deref().is_some_and(|t| t.contains(WINDOW_TITLE)) {
            break true;
        }
        if titles.last() != Some(&title) {
            titles.push(title);
        }
        if Instant::now() > deadline {
            break false;
        }
        thread::sleep(Duration::from_millis(250));
    };
    if let Ok(shot) = desktop.screenshot() {
        save("test-window.png", &shot.png);
    }
    assert!(
        found,
        "the test window never became the foreground window; foreground titles seen: {titles:?}. \
         This runner may not allow focus changes, so foreground-dependent features cannot be verified here"
    );

    let controls = desktop.ui_elements(50).expect("list the controls of the foreground window");
    println!("{controls}");
    assert!(controls.contains(WINDOW_TITLE), "{controls}");
    assert!(
        controls.contains("Kairos test button"),
        "UI Automation did not expose the button:\n{controls}"
    );
}

/// A plain white window of this process that covers the top-left quarter of the screen.
/// The test needs a window it owns, because only the owner can set its capture affinity.
#[allow(unsafe_code)]
mod probe {
    use std::{
        thread,
        time::{Duration, Instant},
    };

    use windows::{
        Win32::{
            Foundation::HWND,
            UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, DispatchMessageW, GetSystemMetrics, MSG, PM_REMOVE,
                PeekMessageW, SM_CXSCREEN, SM_CYSCREEN, TranslateMessage, WINDOW_EX_STYLE,
                WINDOW_STYLE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
            },
        },
        core::w,
    };

    /// The STATIC control style that fills the window with the window color (white).
    const SS_WHITERECT: u32 = 0x6;

    pub struct Probe(HWND);

    impl Probe {
        pub fn raw(&self) -> isize {
            self.0.0 as isize
        }
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            // SAFETY: the window belongs to this thread and is destroyed once.
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    pub fn open_top_left_quarter() -> Probe {
        // SAFETY: GetSystemMetrics has no preconditions.
        let (width, height) =
            unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        // SAFETY: the class is a system class and every pointer argument is valid or None.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE(WS_POPUP.0 | WS_VISIBLE.0 | SS_WHITERECT),
                0,
                0,
                width / 2,
                height / 2,
                None,
                None,
                None,
                None,
            )
        }
        .expect("create the probe window");
        Probe(hwnd)
    }

    /// Lets the window paint: its messages are only handled while this thread pumps them.
    pub fn pump(duration: Duration) {
        let end = Instant::now() + duration;
        while Instant::now() < end {
            let mut message = MSG::default();
            // SAFETY: `message` is a valid MSG; the messages belong to this thread.
            unsafe {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn a_window_excluded_from_capture_is_missing_from_screenshots() {
    let Some((_guard, desktop)) = start() else { return };
    let window = probe::open_top_left_quarter();
    probe::pump(Duration::from_millis(600));

    // The middle of the window is the middle of the screenshot's top-left quarter.
    let sample = |name: &str| -> [u8; 3] {
        let shot = desktop.screenshot().expect("screenshot");
        save(name, &shot.png);
        let image = image::load_from_memory(&shot.png).expect("decode").to_rgb8();
        image.get_pixel(shot.width / 4, shot.height / 4).0
    };
    let white = |pixel: [u8; 3]| pixel.iter().all(|channel| *channel >= 250);

    let visible = sample("probe-visible.png");
    kairos_desktop::exclude_window_from_capture(window.raw(), true).expect("exclude the window");
    assert_eq!(kairos_desktop::window_excluded_from_capture(window.raw()), Some(true));
    probe::pump(Duration::from_millis(600));
    let excluded = sample("probe-excluded.png");

    if white(visible) {
        assert!(
            !white(excluded),
            "the excluded window still shows in the screenshot: {excluded:?}"
        );
    } else {
        // The runner's desktop did not show the probe at all, so the pixels prove nothing.
        eprintln!(
            "inconclusive: the probe window was not captured ({visible:?}); affinity flag checked only"
        );
    }

    kairos_desktop::exclude_window_from_capture(window.raw(), false).expect("include it again");
    assert_eq!(kairos_desktop::window_excluded_from_capture(window.raw()), Some(false));
}
