//! The command line of the "start with Windows" entry, and when a registered one must be
//! rewritten. Kept free of the registry so it can be tested everywhere.
//!
//! The entry holds the path of the running program. When the user moves from the zip copy to
//! the installed one (or reinstalls somewhere else) the registered path no longer matches the
//! running program and must follow it.

#![cfg_attr(not(windows), allow(dead_code))]

/// `"<exe>" <args...>`, the path quoted so a folder with spaces still starts.
pub fn command_line(exe: &str, args: &[&str]) -> String {
    let mut command = format!("\"{exe}\"");
    for arg in args {
        command.push(' ');
        command.push_str(arg);
    }
    command
}

/// Windows paths ignore case and accept both separators; blanks around the text do not count.
fn normalize(command: &str) -> String {
    command
        .trim()
        .chars()
        .map(|c| if c == '/' { '\\' } else { c.to_ascii_lowercase() })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether the registered command must be rewritten to `expected`: it is missing, or it names a
/// different program path or different arguments.
pub fn needs_refresh(registered: Option<&str>, expected: &str) -> bool {
    match registered {
        None => true,
        Some(registered) => normalize(registered) != normalize(expected),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Users\me\AppData\Local\Programs\Kairos\Kairos.exe";

    #[test]
    fn the_command_quotes_the_path_and_appends_arguments() {
        assert_eq!(command_line(EXE, &["--hidden"]), format!("\"{EXE}\" --hidden"));
        assert_eq!(command_line("C:\\a b\\K.exe", &[]), "\"C:\\a b\\K.exe\"");
    }

    #[test]
    fn a_matching_entry_is_left_alone() {
        let expected = command_line(EXE, &["--hidden"]);
        assert!(!needs_refresh(Some(&expected), &expected));
        // Case, separators and stray blanks do not make a different program.
        assert!(!needs_refresh(Some(&expected.to_uppercase()), &expected));
        assert!(!needs_refresh(Some(&expected.replace('\\', "/")), &expected));
        assert!(!needs_refresh(Some(&format!("  {expected}  ")), &expected));
    }

    #[test]
    fn a_missing_or_moved_entry_is_refreshed() {
        let expected = command_line(EXE, &["--hidden"]);
        assert!(needs_refresh(None, &expected));
        // From the zip copy to the installed one.
        let zip = command_line(r"C:\Users\me\Downloads\kairos-windows\Kairos.exe", &["--hidden"]);
        assert!(needs_refresh(Some(&zip), &expected));
        // Reinstalled somewhere else.
        let other = command_line(r"D:\Apps\Kairos\Kairos.exe", &["--hidden"]);
        assert!(needs_refresh(Some(&other), &expected));
        // The arguments matter too: without --hidden the app would open a window at logon.
        assert!(needs_refresh(Some(&command_line(EXE, &[])), &expected));
        assert!(needs_refresh(Some(""), &expected));
    }
}
