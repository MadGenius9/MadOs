//! Where a download is saved: a safe file name in the Downloads folder that
//! never replaces an existing file.

use std::path::{Path, PathBuf};

/// Longest file name kept, in bytes (file systems allow 255).
const MAX_NAME: usize = 200;

/// A file name from a server's suggestion: no folders, no hidden or control
/// characters, never empty.
pub fn safe_file_name(suggested: &str) -> String {
    let base = suggested.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .trim_start_matches('.')
        .trim()
        .to_string();
    let mut name = if cleaned.is_empty() || cleaned == ".." {
        "download".to_string()
    } else {
        cleaned
    };
    if name.len() > MAX_NAME {
        let (stem, ext) = split_ext(&name);
        let ext: String = ext.chars().take(16).collect();
        let mut stem = stem.to_string();
        while stem.len() + ext.len() > MAX_NAME {
            stem.pop();
        }
        name = format!("{stem}{ext}");
    }
    name
}

/// `("report", ".pdf")`; `(".tar.gz" counts as one extension)`.
fn split_ext(name: &str) -> (&str, &str) {
    for multi in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst"] {
        if name.len() > multi.len() && name.to_ascii_lowercase().ends_with(multi) {
            let i = name.len() - multi.len();
            return (&name[..i], &name[i..]);
        }
    }
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// `dir/name`, or `dir/name (1).ext`, `(2)`, … when taken.
pub fn unique_destination(dir: &Path, suggested: &str, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let name = safe_file_name(suggested);
    let first = dir.join(&name);
    if !exists(&first) {
        return first;
    }
    let (stem, ext) = split_ext(&name);
    for n in 1..10_000 {
        let p = dir.join(format!("{stem} ({n}){ext}"));
        if !exists(&p) {
            return p;
        }
    }
    dir.join(format!("{stem} ({}){ext}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_made_safe() {
        assert_eq!(safe_file_name("report.pdf"), "report.pdf");
        assert_eq!(safe_file_name("../../.bashrc"), "bashrc");
        assert_eq!(safe_file_name("C:\\x\\evil.exe"), "evil.exe");
        assert_eq!(safe_file_name(""), "download");
        assert_eq!(safe_file_name(".."), "download");
        assert_eq!(safe_file_name("a\nb\u{7}.txt"), "ab.txt");
        let long = format!("{}.zip", "x".repeat(400));
        let s = safe_file_name(&long);
        assert!(s.len() <= MAX_NAME && s.ends_with(".zip"), "{s}");
    }

    #[test]
    fn existing_files_are_never_replaced() {
        let dir = Path::new("/d");
        let taken = ["/d/a.pdf", "/d/a (1).pdf", "/d/x.tar.gz"];
        let exists = |p: &Path| taken.iter().any(|t| Path::new(t) == p);
        assert_eq!(unique_destination(dir, "b.pdf", exists), PathBuf::from("/d/b.pdf"));
        assert_eq!(unique_destination(dir, "a.pdf", exists), PathBuf::from("/d/a (2).pdf"));
        assert_eq!(
            unique_destination(dir, "x.tar.gz", exists),
            PathBuf::from("/d/x (1).tar.gz")
        );
        assert_eq!(
            unique_destination(dir, "../a.pdf", exists),
            PathBuf::from("/d/a (2).pdf")
        );
    }
}
