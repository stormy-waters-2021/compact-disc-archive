//! A disc is a flat set of files. We keep their original bytes, including CUE text.
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};

pub fn files(folder: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(folder).with_context(|| format!("Reading {}", folder.display()))? {
        let entry = entry?;
        ensure!(
            entry.file_type()?.is_file(),
            "Expected a regular file at {}",
            entry.path().display()
        );
        let name = entry
            .file_name()
            .into_string()
            .ok()
            .context("Filenames must be UTF-8")?;
        validate_name(&name)?;
        names.push(name);
    }
    ensure!(!names.is_empty(), "Empty disc folder");
    names.sort();
    for name in &names {
        if name.to_ascii_lowercase().ends_with(".cue") {
            check_cue(&folder.join(name), &names)?;
        }
    }
    Ok(names)
}

// Never allow an archive member to select its own directory or a Windows device.
pub fn validate_name(name: &str) -> Result<()> {
    let invalid = name.is_empty()
        || name.ends_with([' ', '.'])
        || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || name.chars().any(char::is_control);
    ensure!(!invalid, "Invalid filename {name:?}");

    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix)
            .is_some_and(|suffix| suffix.chars().count() == 1 && "0123456789¹²³".contains(suffix))
    });
    ensure!(!device, "Reserved device name {name:?}");
    Ok(())
}

// Catch a missing track before declaring a folder verified. We do not interpret
// track layout, indexes or pregaps, and never rewrite the original sheet.
fn check_cue(path: &Path, names: &[String]) -> Result<()> {
    let cue =
        fs::read_to_string(path).with_context(|| format!("Reading {} as UTF-8", path.display()))?;
    let mut found_file = false;
    for (index, line) in cue.trim_start_matches('\u{feff}').lines().enumerate() {
        let mut parts = line.trim().splitn(2, char::is_whitespace);
        let command = parts.next().unwrap_or_default();
        if !command.eq_ignore_ascii_case("FILE") {
            continue;
        }
        let reference = parts.next().unwrap_or_default().trim_start();
        let (name, _) = cue_reference(reference)
            .with_context(|| format!("Invalid FILE at {} line {}", path.display(), index + 1))?;
        ensure!(
            names.iter().any(|file| file == name),
            "{} references missing file {name:?}",
            path.display()
        );
        found_file = true;
    }
    ensure!(found_file, "No FILE declarations in {}", path.display());
    Ok(())
}

pub(crate) fn cue_reference(reference: &str) -> Option<(&str, &str)> {
    if let Some(quoted) = reference.strip_prefix('"') {
        quoted.split_once('"')
    } else {
        let name = reference.split_whitespace().next()?;
        Some((name, &reference[name.len()..]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_names_cannot_escape_or_select_devices() {
        for name in [
            "", ".", "..", "../bad", "a/b", r"a\b", "a:stream", "NUL.txt", "COM1", "file.", "a\nb",
        ] {
            assert!(validate_name(name).is_err(), "{name:?}");
        }
        assert!(validate_name("Disc (Track 01).bin").is_ok());
    }
}
