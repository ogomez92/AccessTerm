//! The bell's sound: a .wav from the sounds folder beside accessterm.exe, the Windows beep, or
//! nothing. Settings > General > Bell sound picks it, playing each one as it is selected.

use std::path::PathBuf;

/// The setting's value for the Windows beep, the default.
pub const WINDOWS_BEEP: &str = "";
/// The setting's value for a silent bell.
pub const NONE: &str = "none";

/// The sounds folder: beside accessterm.exe, or, for a build run from the source tree, the
/// one in the repository.
pub fn folder() -> Option<PathBuf> {
    let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.join("sounds")));
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("sounds");
    beside.into_iter().chain(std::iter::once(source)).find(|dir| dir.is_dir())
}

/// The .wav files in the sounds folder, by file name, in order.
pub fn available() -> Vec<String> {
    let Some(dir) = folder() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.to_ascii_lowercase().ends_with(".wav"))
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    names
}

/// A file name as it is shown: "2-alert-brass-stab.wav" is "alert brass stab".
pub fn label(name: &str) -> String {
    let stem = name.get(..name.len().saturating_sub(4)).unwrap_or(name);
    let stem = match stem.split_once('-') {
        Some((number, rest)) if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) => rest,
        _ => stem,
    };
    stem.replace(['-', '_'], " ")
}

/// Plays a bell sound setting: a file name from the sounds folder, WINDOWS_BEEP or NONE. A
/// file that is gone falls back to the Windows beep, so a bell is never lost.
pub fn play(choice: &str) {
    match choice {
        NONE => {}
        WINDOWS_BEEP => wxdragon::bell(),
        name => {
            let Some(path) = folder().map(|dir| dir.join(name)).filter(|p| p.is_file()) else {
                wxdragon::bell();
                return;
            };
            use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
            let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                PlaySoundW(wide.as_ptr(), std::ptr::null_mut(), SND_FILENAME | SND_ASYNC | SND_NODEFAULT);
            }
        }
    }
}

/// The bell a program rang, in the sound the settings choose.
pub fn bell() {
    play(&crate::settings::get().bell_sound);
}

#[cfg(test)]
mod tests {
    #[test]
    fn labels_drop_the_number_and_dashes() {
        assert_eq!(super::label("2-alert-brass-stab.wav"), "alert brass stab");
        assert_eq!(super::label("pop-low.wav"), "pop low");
        assert_eq!(super::label("1-subtle-tiny-blip.WAV"), "subtle tiny blip");
    }
}
