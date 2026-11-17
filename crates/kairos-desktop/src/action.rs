//! Computer use actions, parsed from members of Claude's
//! `computer_toolset_20260801` toolset.
//!
//! Coordinates are in screenshot pixels; the platform backend maps them to
//! the physical screen.

use std::time::Duration;

use serde_json::Value;

/// A point in screenshot pixels.
pub type Point = (i64, i64);

const MAX_REPEAT: u64 = 100;
const MAX_SECONDS: f64 = 300.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modifier {
    Ctrl,
    Alt,
    Shift,
    Super,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedKey {
    Return,
    Tab,
    Space,
    Escape,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    CapsLock,
    PrintScreen,
    Menu,
    NumLock,
    F(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Named(NamedKey),
    Char(char),
}

/// A key or combination such as `ctrl+s` or `alt+Tab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyCombo {
    pub modifiers: Vec<Modifier>,
    /// `None` when the combination is only modifiers, e.g. `shift`.
    pub key: Option<Key>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Screenshot,
    /// Region `[x0, y0, x1, y1]` to show at full resolution.
    Zoom {
        region: [i64; 4],
    },
    Click {
        button: MouseButton,
        count: u8,
        at: Option<Point>,
        modifiers: Vec<Modifier>,
    },
    Drag {
        from: Point,
        to: Point,
        modifiers: Vec<Modifier>,
    },
    MouseMove {
        to: Point,
    },
    MouseDown,
    MouseUp,
    CursorPosition,
    Scroll {
        direction: ScrollDirection,
        amount: u32,
        at: Option<Point>,
        modifiers: Vec<Modifier>,
    },
    Type {
        text: String,
    },
    Key {
        combo: KeyCombo,
        repeat: u32,
    },
    HoldKey {
        combo: KeyCombo,
        duration: Duration,
    },
    Wait {
        duration: Duration,
    },
}

impl Action {
    /// Parses a toolset member call: `name` is the member, `input` its input.
    pub fn parse(name: &str, input: &Value) -> Result<Self, String> {
        let click = |button, count| -> Result<Action, String> {
            Ok(Action::Click {
                button,
                count,
                at: optional_point(input, "coordinate")?,
                modifiers: modifiers(input)?,
            })
        };
        Ok(match name {
            "screenshot" => Self::Screenshot,
            "zoom" => {
                let region = input
                    .get("region")
                    .and_then(Value::as_array)
                    .filter(|items| items.len() == 4)
                    .and_then(|items| {
                        let values: Vec<i64> = items.iter().filter_map(number).collect();
                        <[i64; 4]>::try_from(values).ok()
                    })
                    .ok_or("`region` must be [x0, y0, x1, y1]")?;
                if region[2] <= region[0] || region[3] <= region[1] {
                    return Err("`region` must have x1 > x0 and y1 > y0".to_owned());
                }
                Self::Zoom { region }
            }
            "left_click" => click(MouseButton::Left, 1)?,
            "right_click" => click(MouseButton::Right, 1)?,
            "middle_click" => click(MouseButton::Middle, 1)?,
            "double_click" => click(MouseButton::Left, 2)?,
            "triple_click" => click(MouseButton::Left, 3)?,
            "left_click_drag" => Self::Drag {
                from: required_point(input, "start_coordinate")?,
                to: required_point(input, "coordinate")?,
                modifiers: modifiers(input)?,
            },
            "mouse_move" => Self::MouseMove { to: required_point(input, "coordinate")? },
            "left_mouse_down" => Self::MouseDown,
            "left_mouse_up" => Self::MouseUp,
            "cursor_position" => Self::CursorPosition,
            "scroll" => {
                let direction = match input.get("scroll_direction").and_then(Value::as_str) {
                    Some("up") => ScrollDirection::Up,
                    Some("down") => ScrollDirection::Down,
                    Some("left") => ScrollDirection::Left,
                    Some("right") => ScrollDirection::Right,
                    _ => {
                        return Err("`scroll_direction` must be up, down, left or right".to_owned());
                    }
                };
                let amount =
                    input.get("scroll_amount").and_then(number).unwrap_or(3).clamp(1, 100) as u32;
                Self::Scroll {
                    direction,
                    amount,
                    at: optional_point(input, "coordinate")?,
                    modifiers: modifiers(input)?,
                }
            }
            "type" => {
                let text = input.get("text").and_then(Value::as_str).ok_or("`text` is required")?;
                Self::Type { text: text.to_owned() }
            }
            "key" => {
                let combo = parse_combo(
                    input.get("text").and_then(Value::as_str).ok_or("`text` is required")?,
                )?;
                let repeat = input.get("repeat").and_then(number).unwrap_or(1);
                if !(1..=MAX_REPEAT as i64).contains(&repeat) {
                    return Err(format!("`repeat` must be between 1 and {MAX_REPEAT}"));
                }
                Self::Key { combo, repeat: repeat as u32 }
            }
            "hold_key" => Self::HoldKey {
                combo: parse_combo(
                    input.get("text").and_then(Value::as_str).ok_or("`text` is required")?,
                )?,
                duration: seconds(input)?,
            },
            "wait" => Self::Wait { duration: seconds(input)? },
            other => return Err(format!("unknown computer action `{other}`")),
        })
    }

    /// Whether the action only looks at the screen or waits.
    pub fn is_observation(&self) -> bool {
        matches!(
            self,
            Self::Screenshot | Self::Zoom { .. } | Self::CursorPosition | Self::Wait { .. }
        )
    }

    /// One-line description for progress output.
    pub fn summary(&self) -> String {
        let at =
            |point: &Option<Point>| point.map(|(x, y)| format!(" ({x}, {y})")).unwrap_or_default();
        match self {
            Self::Screenshot => "screenshot".to_owned(),
            Self::Zoom { region: [x0, y0, x1, y1] } => format!("zoom ({x0}, {y0})–({x1}, {y1})"),
            Self::Click { button, count, at: point, .. } => {
                let kind = match (button, count) {
                    (MouseButton::Left, 2) => "double click",
                    (MouseButton::Left, 3) => "triple click",
                    (MouseButton::Left, _) => "click",
                    (MouseButton::Right, _) => "right click",
                    (MouseButton::Middle, _) => "middle click",
                };
                format!("{kind}{}", at(point))
            }
            Self::Drag { from, to, .. } => {
                format!("drag ({}, {}) → ({}, {})", from.0, from.1, to.0, to.1)
            }
            Self::MouseMove { to } => format!("move mouse ({}, {})", to.0, to.1),
            Self::MouseDown => "mouse down".to_owned(),
            Self::MouseUp => "mouse up".to_owned(),
            Self::CursorPosition => "cursor position".to_owned(),
            Self::Scroll { direction, amount, at: point, .. } => {
                format!("scroll {direction:?} {amount}{}", at(point)).to_lowercase()
            }
            Self::Type { text } => {
                let preview: String = text.chars().take(40).collect();
                let more = if text.chars().count() > 40 { "…" } else { "" };
                format!("type \"{preview}{more}\"")
            }
            Self::Key { combo, repeat } => {
                let times = if *repeat > 1 { format!(" ×{repeat}") } else { String::new() };
                format!("key {}{times}", combo_label(combo))
            }
            Self::HoldKey { combo, duration } => {
                format!("hold {} {:.1}s", combo_label(combo), duration.as_secs_f64())
            }
            Self::Wait { duration } => format!("wait {:.1}s", duration.as_secs_f64()),
        }
    }
}

fn combo_label(combo: &KeyCombo) -> String {
    let mut parts: Vec<String> =
        combo.modifiers.iter().map(|m| format!("{m:?}").to_lowercase()).collect();
    match combo.key {
        Some(Key::Char(c)) => parts.push(c.to_string()),
        Some(Key::Named(NamedKey::F(n))) => parts.push(format!("F{n}")),
        Some(Key::Named(named)) => parts.push(format!("{named:?}")),
        None => {}
    }
    parts.join("+")
}

fn number(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_f64().filter(|f| f.is_finite()).map(|f| f.round() as i64))
}

fn optional_point(input: &Value, field: &str) -> Result<Option<Point>, String> {
    match input.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) if items.len() == 2 => {
            match (number(&items[0]), number(&items[1])) {
                (Some(x), Some(y)) => Ok(Some((x, y))),
                _ => Err(format!("`{field}` must be [x, y] numbers")),
            }
        }
        Some(_) => Err(format!("`{field}` must be [x, y]")),
    }
}

fn required_point(input: &Value, field: &str) -> Result<Point, String> {
    optional_point(input, field)?.ok_or_else(|| format!("`{field}` is required"))
}

fn seconds(input: &Value) -> Result<Duration, String> {
    let value =
        input.get("duration").and_then(Value::as_f64).ok_or("`duration` (seconds) is required")?;
    if !(0.0..=MAX_SECONDS).contains(&value) {
        return Err(format!("`duration` must be between 0 and {MAX_SECONDS} seconds"));
    }
    Ok(Duration::from_secs_f64(value))
}

fn modifiers(input: &Value) -> Result<Vec<Modifier>, String> {
    match input.get("text").and_then(Value::as_str) {
        None | Some("") => Ok(Vec::new()),
        Some(text) => {
            let combo = parse_combo(text)?;
            if combo.key.is_some() {
                return Err(format!("`text` must only name modifier keys, got {text:?}"));
            }
            Ok(combo.modifiers)
        }
    }
}

/// Parses `ctrl+shift+s`, `Return`, `alt+Tab`, `F5`. Names follow the
/// xdotool style Claude uses and are case-insensitive.
pub fn parse_combo(text: &str) -> Result<KeyCombo, String> {
    // A trailing "++" (or a lone "+") means the plus key itself.
    let (body, plus) = match text.trim() {
        "+" => ("", true),
        trimmed => match trimmed.strip_suffix("++") {
            Some(body) => (body, true),
            None => (trimmed, false),
        },
    };
    let mut modifiers = Vec::new();
    let mut key = plus.then_some(Key::Char('+'));
    let parts: Vec<&str> =
        if body.is_empty() { Vec::new() } else { body.split('+').map(str::trim).collect() };
    for part in parts {
        if part.is_empty() {
            return Err(format!("cannot read key combination {text:?}"));
        }
        if let Some(modifier) = modifier(part) {
            if !modifiers.contains(&modifier) {
                modifiers.push(modifier);
            }
            continue;
        }
        if key.is_some() {
            return Err(format!("key combination {text:?} names more than one key"));
        }
        key = Some(parse_key(part).ok_or_else(|| format!("unknown key {part:?} in {text:?}"))?);
    }
    if key.is_none() && modifiers.is_empty() {
        return Err(format!("cannot read key combination {text:?}"));
    }
    Ok(KeyCombo { modifiers, key })
}

fn modifier(name: &str) -> Option<Modifier> {
    Some(match name.to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "control_l" | "control_r" => Modifier::Ctrl,
        "alt" | "alt_l" | "alt_r" | "option" => Modifier::Alt,
        "shift" | "shift_l" | "shift_r" => Modifier::Shift,
        "super" | "super_l" | "super_r" | "win" | "windows" | "meta" | "cmd" | "command" => {
            Modifier::Super
        }
        _ => return None,
    })
}

fn parse_key(name: &str) -> Option<Key> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Some(Key::Char(c.to_ascii_lowercase()));
    }
    let lower = name.to_ascii_lowercase().replace('-', "_");
    if let Some(n) =
        lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()).filter(|n| (1..=24).contains(n))
    {
        return Some(Key::Named(NamedKey::F(n)));
    }
    let named = match lower.as_str() {
        "return" | "enter" | "kp_enter" => NamedKey::Return,
        "tab" => NamedKey::Tab,
        "space" => NamedKey::Space,
        "escape" | "esc" => NamedKey::Escape,
        "backspace" | "back_space" => NamedKey::Backspace,
        "delete" | "del" => NamedKey::Delete,
        "insert" | "ins" => NamedKey::Insert,
        "home" => NamedKey::Home,
        "end" => NamedKey::End,
        "page_up" | "pageup" | "prior" => NamedKey::PageUp,
        "page_down" | "pagedown" | "next" => NamedKey::PageDown,
        "up" | "arrowup" | "up_arrow" => NamedKey::Up,
        "down" | "arrowdown" | "down_arrow" => NamedKey::Down,
        "left" | "arrowleft" | "left_arrow" => NamedKey::Left,
        "right" | "arrowright" | "right_arrow" => NamedKey::Right,
        "caps_lock" | "capslock" => NamedKey::CapsLock,
        "print" | "printscreen" | "print_screen" | "sys_req" => NamedKey::PrintScreen,
        "menu" | "apps" => NamedKey::Menu,
        "num_lock" | "numlock" => NamedKey::NumLock,
        "minus" => return Some(Key::Char('-')),
        "plus" => return Some(Key::Char('+')),
        "equal" | "equals" => return Some(Key::Char('=')),
        "comma" => return Some(Key::Char(',')),
        "period" => return Some(Key::Char('.')),
        "slash" => return Some(Key::Char('/')),
        "backslash" => return Some(Key::Char('\\')),
        "semicolon" => return Some(Key::Char(';')),
        "apostrophe" => return Some(Key::Char('\'')),
        "grave" => return Some(Key::Char('`')),
        "bracketleft" => return Some(Key::Char('[')),
        "bracketright" => return Some(Key::Char(']')),
        _ => return None,
    };
    Some(Key::Named(named))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(name: &str, input: Value) -> Result<Action, String> {
        Action::parse(name, &input)
    }

    #[test]
    fn parses_clicks_with_and_without_coordinates() {
        assert_eq!(
            parse("left_click", json!({"coordinate": [512, 742]})),
            Ok(Action::Click {
                button: MouseButton::Left,
                count: 1,
                at: Some((512, 742)),
                modifiers: vec![]
            })
        );
        assert_eq!(
            parse("double_click", json!({})),
            Ok(Action::Click { button: MouseButton::Left, count: 2, at: None, modifiers: vec![] })
        );
        assert_eq!(
            parse("right_click", json!({"coordinate": [1.6, 2.4], "text": "ctrl+shift"})),
            Ok(Action::Click {
                button: MouseButton::Right,
                count: 1,
                at: Some((2, 2)),
                modifiers: vec![Modifier::Ctrl, Modifier::Shift],
            })
        );
        assert!(parse("left_click", json!({"coordinate": [1]})).is_err());
        assert!(parse("left_click", json!({"text": "ctrl+s"})).is_err());
    }

    #[test]
    fn parses_every_member() {
        for (name, input) in [
            ("screenshot", json!({})),
            ("zoom", json!({"region": [0, 0, 100, 50]})),
            ("middle_click", json!({})),
            ("triple_click", json!({"coordinate": [1, 2]})),
            ("left_click_drag", json!({"start_coordinate": [1, 2], "coordinate": [3, 4]})),
            ("mouse_move", json!({"coordinate": [5, 6]})),
            ("left_mouse_down", json!({})),
            ("left_mouse_up", json!({})),
            ("cursor_position", json!({})),
            ("scroll", json!({"scroll_direction": "down", "scroll_amount": 5})),
            ("type", json!({"text": "안녕하세요"})),
            ("key", json!({"text": "ctrl+s"})),
            ("hold_key", json!({"text": "shift", "duration": 1.5})),
            ("wait", json!({"duration": 2})),
        ] {
            let action = parse(name, input).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(!action.summary().is_empty());
        }
        assert!(parse("teleport", json!({})).is_err());
        assert!(parse("zoom", json!({"region": [10, 10, 5, 20]})).is_err());
        assert!(parse("wait", json!({"duration": 301})).is_err());
        assert!(parse("key", json!({"text": "a", "repeat": 0})).is_err());
        assert!(parse("scroll", json!({"scroll_direction": "sideways"})).is_err());
    }

    #[test]
    fn observation_actions_are_marked() {
        assert!(Action::Screenshot.is_observation());
        assert!(parse("wait", json!({"duration": 1})).expect("wait").is_observation());
        assert!(!parse("type", json!({"text": "x"})).expect("type").is_observation());
    }

    #[test]
    fn parses_key_combinations() {
        let combo = parse_combo("ctrl+shift+S").expect("combo");
        assert_eq!(combo.modifiers, [Modifier::Ctrl, Modifier::Shift]);
        assert_eq!(combo.key, Some(Key::Char('s')));
        assert_eq!(parse_combo("Return").expect("return").key, Some(Key::Named(NamedKey::Return)));
        assert_eq!(parse_combo("alt+Tab").expect("alt tab").key, Some(Key::Named(NamedKey::Tab)));
        assert_eq!(parse_combo("F5").expect("f5").key, Some(Key::Named(NamedKey::F(5))));
        assert_eq!(
            parse_combo("Page_Down").expect("pgdn").key,
            Some(Key::Named(NamedKey::PageDown))
        );
        assert_eq!(parse_combo("super").expect("win").modifiers, [Modifier::Super]);
        assert_eq!(parse_combo("ctrl++").expect("plus").key, Some(Key::Char('+')));
        assert_eq!(parse_combo("ctrl+minus").expect("minus").key, Some(Key::Char('-')));
        assert!(parse_combo("ctrl+a+b").is_err());
        assert!(parse_combo("hyperkey").is_err());
        assert!(parse_combo("").is_err());
    }

    #[test]
    fn summaries_are_readable() {
        assert_eq!(
            parse("left_click", json!({"coordinate": [1, 2]})).expect("click").summary(),
            "click (1, 2)"
        );
        assert_eq!(
            parse("key", json!({"text": "ctrl+s", "repeat": 2})).expect("key").summary(),
            "key ctrl+s ×2"
        );
        assert_eq!(
            parse("scroll", json!({"scroll_direction": "up", "scroll_amount": 3}))
                .expect("scroll")
                .summary(),
            "scroll up 3"
        );
    }
}
