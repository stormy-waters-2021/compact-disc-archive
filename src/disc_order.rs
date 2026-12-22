//! Disc positions come from explicit labels, never track numbers or release years.
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct DiscOrder {
    /// Zero-based input positions in the order to write.
    pub indices: Vec<usize>,
    pub explanation: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Label {
    Missing,
    Ambiguous,
    Number(u32),
}

fn label(name: &str) -> Label {
    let mut result = Label::Missing;
    let lower = name.to_ascii_lowercase();
    for (start, _) in lower.match_indices(['d', 'c']) {
        if lower[..start].ends_with(char::is_alphanumeric) {
            continue;
        }
        let tail = &lower[start..];
        let Some(rest) = ["disc", "disk", "cd"]
            .iter()
            .find_map(|word| tail.strip_prefix(word))
        else {
            continue;
        };
        let rest = rest.trim_start_matches([' ', '-', '_', '.', '#']);
        let length = rest.bytes().take_while(u8::is_ascii_digit).count();
        if length == 0 {
            continue;
        }
        let suffix = &rest[length..];
        if suffix.starts_with(char::is_alphanumeric)
            || suffix
                .strip_prefix(['-', '/', '&'])
                .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
        {
            return Label::Ambiguous;
        }
        let Ok(n) = rest[..length].parse::<u32>() else {
            return Label::Ambiguous;
        };
        if n == 0 || result != Label::Missing {
            return Label::Ambiguous;
        }
        result = Label::Number(n);
    }
    result
}

fn path_label(path: &Path) -> Label {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return Label::Missing;
    };
    label(name)
}

/// Preview folder and archive names without opening the inputs or reading a DAT.
pub fn preview_disc_order(paths: &[PathBuf]) -> DiscOrder {
    resolve(paths, std::iter::repeat(""), false)
}

pub(crate) fn resolve<'a>(
    paths: &[PathBuf],
    releases: impl Iterator<Item = &'a str>,
    keep_input_order: bool,
) -> DiscOrder {
    let original = |explanation| DiscOrder {
        indices: (0..paths.len()).collect(),
        explanation,
    };
    if keep_input_order {
        return original("Kept the supplied disc order.");
    }
    let mut from_dat = 0;
    let mut numbers = Vec::with_capacity(paths.len());
    for (path, release) in paths.iter().zip(releases) {
        let number = match label(release) {
            Label::Missing => path_label(path),
            other => {
                from_dat += 1;
                other
            }
        };
        let Label::Number(n) = number else {
            return original("Disc numbers are missing or ambiguous. Kept the supplied order.");
        };
        numbers.push(n);
    }
    debug_assert_eq!(numbers.len(), paths.len());
    let mut indices: Vec<_> = (0..numbers.len()).collect();
    indices.sort_unstable_by_key(|&i| numbers[i]);
    if indices
        .windows(2)
        .any(|pair| numbers[pair[0]] == numbers[pair[1]])
    {
        return original("Duplicate disc numbers. Kept the supplied order.");
    }
    let explanation = if from_dat == 0 {
        "Sorted by disc numbers in folder and archive names."
    } else if from_dat == paths.len() {
        "Sorted by disc numbers in verified Redump DAT entries."
    } else {
        "Sorted by verified Redump DAT entries and input names."
    };
    DiscOrder {
        indices,
        explanation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_labels_numerically_and_prefers_verified_releases() {
        let paths = ["Game (USA) (Disc 10)", "Disc-02.cdla", "Game_CD1"].map(PathBuf::from);
        assert_eq!(preview_disc_order(&paths).indices, [2, 1, 0]);
        let releases = ["Game (Disc 1 of 3)", "Game (DISK 03)", "Game (Disc 2)"];
        assert_eq!(
            resolve(&paths, releases.into_iter(), false).indices,
            [0, 2, 1]
        );
        assert_eq!(
            resolve(&paths, releases.into_iter(), true).indices,
            [0, 1, 2]
        );
        assert_eq!(
            resolve(&paths, ["Disc 3", "", ""].into_iter(), false).indices,
            [2, 1, 0]
        );
    }

    #[test]
    fn ambiguous_sets_keep_the_entire_original_order() {
        for name in [
            "Bonus",
            "Track 01",
            "Movie 1999",
            "Disc 1a",
            "Disc 1-2",
            "Disc 0",
            "Disc 1 CD2",
            "Disc 02",
            "SoundtrackCD1",
        ] {
            let paths = ["Disc 3", "Disc 2", name].map(PathBuf::from);
            assert_eq!(preview_disc_order(&paths).indices, [0, 1, 2], "{name}");
        }
        let paths = ["Disc 2", "Disc 1"].map(PathBuf::from);
        assert_eq!(
            resolve(&paths, ["Disc 1", "Disc 1"].into_iter(), false).indices,
            [0, 1]
        );
    }
}
