//! Paths as people and other programs read them. On Windows `std::fs::canonicalize` answers in the
//! verbatim form (`\\?\C:\...`), which many programs cannot open, other systems cannot read in a
//! project file, and nobody wants to see. Everywhere else these are plain `std` calls.

use std::path::{Path, PathBuf};

/// `std::fs::canonicalize`, in the plain form where that names the same file.
pub fn canonicalize(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(plain)
}

/// `path` without the verbatim prefix `\\?\` where the plain form names the same file, that is when
/// Windows reads every name in it back as it is. Other paths, and every path on other systems,
/// stay as they are.
pub fn plain(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::path::{Component, Prefix};
        let mut parts = path.components();
        let Some(Component::Prefix(prefix)) = parts.next() else { return path };
        let mut out = match prefix.kind() {
            Prefix::VerbatimDisk(d) => PathBuf::from(format!("{}:\\", d as char)),
            Prefix::VerbatimUNC(server, share) => {
                let mut s = OsString::from(r"\\");
                s.push(server);
                s.push(r"\");
                s.push(share);
                s.push(r"\");
                PathBuf::from(s)
            }
            _ => return path,
        };
        for c in parts {
            match c {
                Component::RootDir => {}
                Component::Normal(n) if n.to_str().is_some_and(|n| win32_name_problem(n).is_none()) => out.push(n),
                _ => return path,
            }
        }
        out
    }
    #[cfg(not(windows))]
    path
}

/// Why Windows would not read `name` back as itself in a plain path, if it would not. Such names
/// can only be made and opened through `\\?\` paths, Explorer and most programs cannot open them.
pub fn win32_name_problem(name: &str) -> Option<&'static str> {
    #[rustfmt::skip]
    const DEVICES: [&str; 28] = [
        "CON", "PRN", "AUX", "NUL",
        "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "COM\u{b9}", "COM\u{b2}", "COM\u{b3}",
        "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "LPT\u{b9}", "LPT\u{b2}", "LPT\u{b3}",
    ];
    if name.chars().any(|c| c < ' ' || r#"<>:"/\|?*"#.contains(c)) {
        return Some(r#"holds a character Windows reserves (< > : " / \ | ? * or a control character)"#);
    }
    if name.ends_with(['.', ' ']) {
        return Some("ends in a dot or a space, which Windows drops");
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    if DEVICES.iter().any(|d| d.eq_ignore_ascii_case(stem)) {
        return Some("is the name of a device in Windows");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_windows_reads_back_differently() {
        for bad in ["bee.", "bee ", "a:b", "a?b", "a*b", "a<b", "a\"b", "a|b", "a\tb", "CON", "nul", "Com1", "LPT9.txt", "aux .md"] {
            assert!(win32_name_problem(bad).is_some(), "{bad}");
        }
        for good in ["01-bee", "bee.dng", ".hidden", "Fotos März", "console", "COM10", "a b", "...x"] {
            assert_eq!(win32_name_problem(good), None, "{good}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn verbatim_paths_come_back_plain() {
        let p = |s: &str| plain(PathBuf::from(s));
        assert_eq!(p(r"\\?\C:\Users\me\Fotos März\a.dng"), PathBuf::from(r"C:\Users\me\Fotos März\a.dng"));
        assert_eq!(p(r"\\?\D:\"), PathBuf::from(r"D:\"));
        assert_eq!(p(r"\\?\UNC\nas\photos\2026"), PathBuf::from(r"\\nas\photos\2026"));
        // names plain paths would change stay verbatim
        assert_eq!(p(r"\\?\C:\x\bee.\a.dng"), PathBuf::from(r"\\?\C:\x\bee.\a.dng"));
        assert_eq!(p(r"\\?\C:\x\NUL"), PathBuf::from(r"\\?\C:\x\NUL"));
        assert_eq!(p(r"C:\x\a.dng"), PathBuf::from(r"C:\x\a.dng"));
        let here = canonicalize(Path::new(".")).unwrap();
        assert!(!here.as_os_str().to_string_lossy().starts_with(r"\\?\"), "{}", here.display());
        assert_eq!(std::fs::canonicalize(&here).unwrap(), std::fs::canonicalize(".").unwrap());
    }
}
