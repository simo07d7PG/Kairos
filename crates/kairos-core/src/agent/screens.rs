//! Keeps the screenshots Claude took as files in the task directory.
//!
//! The conversation replaces old images with a note (see `images`), so the
//! files are the lasting record the user can look back at. They are
//! numbered in the order they were taken and capped per task; when the cap is
//! passed the oldest are deleted.

use std::{fs, io, path::Path};

/// Folder under the task directory that holds the screenshots.
pub const DIR: &str = "screens";
/// Most screenshots kept per task.
pub const MAX_KEPT: usize = 400;

/// A screenshot that was written.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Saved {
    /// File name inside the screens folder, e.g. `0007.png`.
    pub file: String,
    /// How many older files this save deleted to stay within the cap.
    pub dropped: usize,
}

fn number_of(name: &str) -> Option<u32> {
    let digits = name.strip_suffix(".png")?;
    (digits.len() >= 4 && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

fn numbers(dir: &Path) -> Vec<u32> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries.flatten().filter_map(|entry| number_of(&entry.file_name().to_string_lossy())).collect()
}

/// The number the next screenshot gets: one past the highest on disk, so a
/// resumed task never reuses a name.
pub(super) fn next_number(dir: &Path) -> u32 {
    numbers(dir).into_iter().max().map_or(1, |n| n.saturating_add(1))
}

/// Writes `png` as screenshot `number` and deletes the oldest files beyond `max`.
pub(super) fn save(dir: &Path, number: u32, png: &[u8], max: usize) -> io::Result<Saved> {
    fs::create_dir_all(dir)?;
    let file = format!("{number:04}.png");
    // Renamed into place so a viewer never reads a half-written file.
    let temporary = dir.join(format!("{file}.tmp"));
    fs::write(&temporary, png)?;
    fs::rename(&temporary, dir.join(&file))?;

    let mut all = numbers(dir);
    all.sort_unstable();
    let excess = all.len().saturating_sub(max.max(1));
    for old in &all[..excess] {
        // A file that cannot be removed is simply kept.
        let _ = fs::remove_file(dir.join(format!("{old:04}.png")));
    }
    Ok(Saved { file, dropped: excess })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_continue_after_the_highest_file() {
        let temp = tempfile::tempdir().expect("temp");
        assert_eq!(next_number(&temp.path().join("none")), 1);
        assert_eq!(next_number(temp.path()), 1);
        fs::write(temp.path().join("0003.png"), "x").expect("write");
        fs::write(temp.path().join("notes.txt"), "x").expect("write");
        fs::write(temp.path().join("12.png"), "x").expect("write");
        assert_eq!(next_number(temp.path()), 4);
    }

    #[test]
    fn the_oldest_files_go_when_the_cap_is_passed() {
        let temp = tempfile::tempdir().expect("temp");
        let mut dropped = Vec::new();
        for number in 1..=5 {
            let saved = save(temp.path(), number, b"png", 3).expect("save");
            assert_eq!(saved.file, format!("{number:04}.png"));
            dropped.push(saved.dropped);
        }
        assert_eq!(dropped, [0, 0, 0, 1, 1]);
        let mut left = numbers(temp.path());
        left.sort_unstable();
        assert_eq!(left, [3, 4, 5]);
        assert!(!temp.path().join("0005.png.tmp").exists());
    }

    #[test]
    fn numbers_past_four_digits_sort_numerically() {
        let temp = tempfile::tempdir().expect("temp");
        for number in [9999, 10000, 10001] {
            save(temp.path(), number, b"png", 2).expect("save");
        }
        let mut left = numbers(temp.path());
        left.sort_unstable();
        assert_eq!(left, [10000, 10001]);
    }
}
