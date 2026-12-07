// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from SMD Win (DiskAdvancedService.GetTrimStatusAsync) © Paul Chirilă — unofficial Rust port.
//
//! Whether Windows sends TRIM to SSDs, read from `fsutil behavior query DisableDeleteNotify`. Read-only, and it works
//! without administrator rights. Call from a worker thread: fsutil takes a moment to start.

/// The DisableDeleteNotify setting per file system: Some(true) = TRIM is off, None = not reported.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeleteNotify {
    pub ntfs: Option<bool>,
    pub refs: Option<bool>,
    /// Windows 7 prints a single line without the file system name; it applies to NTFS.
    pub unnamed: Option<bool>,
}

impl DeleteNotify {
    /// Whether TRIM is off for a volume formatted with `fs`; None for file systems TRIM does not apply to, or when the
    /// setting could not be read.
    pub fn disabled_for(&self, fs: &str) -> Option<bool> {
        if fs.eq_ignore_ascii_case("NTFS") {
            self.ntfs.or(self.unnamed)
        } else if fs.eq_ignore_ascii_case("ReFS") {
            self.refs.or(self.unnamed)
        } else {
            None
        }
    }
}

pub fn query() -> DeleteNotify {
    parse(&crate::util::run_text("fsutil", &["behavior", "query", "DisableDeleteNotify"]))
}

/// "NTFS DisableDeleteNotify = 0  (Disabled)" per line. Only the digit after "=" counts: the words in brackets are
/// translated, and "Disabled" there means the *setting* is off, i.e. TRIM is on.
pub fn parse(text: &str) -> DeleteNotify {
    let mut out = DeleteNotify::default();
    for line in text.lines() {
        let Some((left, right)) = line.split_once('=') else { continue };
        let left = left.trim().to_ascii_lowercase();
        let Some(prefix) = left.strip_suffix("disabledeletenotify") else { continue };
        let Some(digit) = right.trim_start().chars().next().and_then(|c| c.to_digit(10)) else { continue };
        let disabled = Some(digit != 0);
        match prefix.trim() {
            "ntfs" => out.ntfs = disabled,
            "refs" => out.refs = disabled,
            "" => out.unnamed = disabled,
            _ => {}
        }
    }
    out
}

/// What one volume's TRIM line says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrimState {
    On,
    Off,
    /// Not an SSD, or a file system without TRIM.
    NotApplicable,
    Unknown,
}

/// The state and the wording of the original for a volume (`fs`) on a drive (`is_hdd`).
pub fn describe(fs: &str, is_hdd: bool, dn: &DeleteNotify) -> (TrimState, String) {
    let fs = fs.trim();
    let named = fs.eq_ignore_ascii_case("NTFS") || fs.eq_ignore_ascii_case("ReFS");
    if !named {
        let shown = if fs.is_empty() { "?".to_string() } else { fs.to_ascii_uppercase() };
        return (TrimState::NotApplicable, format!("{shown} — TRIM not applicable"));
    }
    if is_hdd {
        return (TrimState::NotApplicable, "TRIM not applicable — mechanical drive (HDD)".into());
    }
    match dn.disabled_for(fs) {
        Some(false) => (TrimState::On, "TRIM enabled".into()),
        Some(true) => (TrimState::Off, format!("TRIM disabled — fsutil behavior set DisableDeleteNotify {} 0", if fs.eq_ignore_ascii_case("ReFS") { "ReFS" } else { "NTFS" })),
        None => (TrimState::Unknown, "Cannot query TRIM".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_digit_not_the_translated_words() {
        let dn = parse("NTFS DisableDeleteNotify = 0  (Disabled)\r\nReFS DisableDeleteNotify = 1  (Activé)\r\n");
        assert_eq!(dn, DeleteNotify { ntfs: Some(false), refs: Some(true), unnamed: None });
        assert_eq!(dn.disabled_for("ntfs"), Some(false));
        assert_eq!(dn.disabled_for("ReFS"), Some(true));
        assert_eq!(dn.disabled_for("FAT32"), None);
    }

    #[test]
    fn old_single_line_applies_to_both() {
        let dn = parse("DisableDeleteNotify = 1\n");
        assert_eq!(dn.disabled_for("NTFS"), Some(true));
        assert_eq!(dn.disabled_for("ReFS"), Some(true));
    }

    #[test]
    fn no_output_is_unknown() {
        let dn = parse("The FSUTIL utility requires that you have administrative privileges.\n");
        assert_eq!(dn, DeleteNotify::default());
        assert_eq!(describe("NTFS", false, &dn).0, TrimState::Unknown);
    }

    #[test]
    fn descriptions() {
        let on = parse("NTFS DisableDeleteNotify = 0\nReFS DisableDeleteNotify = 0\n");
        assert_eq!(describe("NTFS", false, &on), (TrimState::On, "TRIM enabled".into()));
        assert_eq!(describe("NTFS", true, &on).0, TrimState::NotApplicable);
        assert_eq!(describe("FAT32", false, &on), (TrimState::NotApplicable, "FAT32 — TRIM not applicable".into()));
        assert_eq!(describe("", false, &on).1, "? — TRIM not applicable");
        let off = parse("NTFS DisableDeleteNotify = 1\n");
        assert_eq!(describe("NTFS", false, &off), (TrimState::Off, "TRIM disabled — fsutil behavior set DisableDeleteNotify NTFS 0".into()));
    }
}
