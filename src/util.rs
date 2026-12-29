//! Small pure helpers: file-name sanitising, key validation, size formatting.

/// Characters Windows (and therefore the original script) refuses in file names,
/// plus `[` and `]` which the original `Remove-InvalidChars` also stripped.
fn is_forbidden(c: char) -> bool {
    c.is_control() || matches!(c, '[' | ']' | '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

/// Make a single path component safe: no separators, no `..`, no trailing dots/spaces.
/// This is the only thing standing between Plex-supplied names and the local file system,
/// so it is deliberately strict.
pub fn sanitize_component(name: &str) -> String {
    let cleaned: String = name.chars().filter(|c| !is_forbidden(*c)).collect();
    let cleaned = cleaned.trim().trim_end_matches(['.', ' ']).trim_start().to_string();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '.') {
        "_".to_string()
    } else {
        truncate_keep_ext(&cleaned, 200)
    }
}

/// Shorten very long names to `max` bytes while keeping a short extension intact.
fn truncate_keep_ext(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if name.len() - i <= 8 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let budget = max.saturating_sub(ext.len());
    let mut end = budget.min(stem.len());
    while end > 0 && !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &stem[..end], ext)
}

/// Last segment of a path from the Plex server, which may use `/` or `\` separators.
pub fn file_leaf(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Plex rating keys are numeric. Anything else is rejected before it can reach a URL.
pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
}

/// Part keys come back from the Plex server (e.g. `/library/parts/123/456/file.mkv`).
/// We only follow ones that stay inside `/library/`.
pub fn is_valid_part_key(key: &str) -> bool {
    if !(key.starts_with("/library/") && !key.contains("..") && !key.contains("//")) {
        return false;
    }
    let bytes = key.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            // Allow ordinary percent-escapes (spaces etc.) but not ones that decode to `.`, `/`, `\`
            // or NUL, which URL parsers would turn back into path traversal.
            let hex = key.get(i + 1..i + 3).unwrap_or("");
            if hex.len() != 2 || !hex.bytes().all(|h| h.is_ascii_hexdigit()) {
                return false;
            }
            if matches!(hex.to_ascii_lowercase().as_str(), "2e" | "2f" | "5c" | "00") {
                return false;
            }
            i += 3;
            continue;
        }
        if !(b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'.' | b'~' | b'+' | b' ')) {
            return false;
        }
        i += 1;
    }
    true
}

/// Validate a user-entered download folder and return it relative to `root` ("" = root itself).
/// Accepts either a path inside `root` (`/downloads/movies`) or a relative one (`movies`, `a/b`).
/// Anything that could leave `root` (`..`, other absolute paths, control characters) is rejected.
pub fn normalize_subdir(root: &std::path::Path, input: &str) -> Result<String, String> {
    use std::path::Component;
    let input = input.trim();
    if input.is_empty() {
        return Ok(String::new());
    }
    if input.chars().any(|c| c.is_control()) {
        return Err("Folder contains invalid characters".into());
    }
    let p = std::path::Path::new(input);
    let rel = if p.is_absolute() {
        p.strip_prefix(root)
            .map_err(|_| format!("Folder must be inside {}", root.display()))?
    } else {
        p
    };
    let mut parts: Vec<String> = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => return Err("Folder cannot contain '..' or leave the download folder".into()),
        }
    }
    // `incomplete` is reserved for in-progress downloads.
    if parts.first().is_some_and(|p| p.eq_ignore_ascii_case(crate::config::INCOMPLETE_DIR)) {
        return Err(format!("'{}' is reserved for unfinished downloads", crate::config::INCOMPLETE_DIR));
    }
    Ok(parts.join("/"))
}

/// Human readable size, same format as the original `byteSize` ("12.3 MB").
pub fn byte_size(n: u64) -> String {
    const SUFFIX: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < SUFFIX.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{:.1} {}", v, SUFFIX[i])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_invalid_and_brackets() {
        assert_eq!(sanitize_component("Dr. Strangelove: or [How] I?"), "Dr. Strangelove or How I");
        assert_eq!(sanitize_component("AC/DC"), "ACDC");
        assert_eq!(sanitize_component("a\\b|c*d\"e<f>g"), "abcdefg");
    }

    #[test]
    fn sanitize_blocks_traversal() {
        assert_eq!(sanitize_component(".."), "_");
        assert_eq!(sanitize_component("."), "_");
        assert_eq!(sanitize_component(""), "_");
        // Separators are removed, so this is one harmless file name, never a path.
        let out = sanitize_component("../../etc/passwd");
        assert_eq!(out, "....etcpasswd");
        assert!(!out.contains('/') && !out.contains('\\') && out != "..");
        assert_eq!(sanitize_component("  trailing. . "), "trailing");
    }

    #[test]
    fn sanitize_truncates_but_keeps_extension() {
        let long = format!("{}.mkv", "x".repeat(400));
        let out = sanitize_component(&long);
        assert!(out.len() <= 200);
        assert!(out.ends_with(".mkv"));
    }

    #[test]
    fn leaf_handles_both_separators() {
        assert_eq!(file_leaf("/data/Movies/A (2020)/A.mkv"), "A.mkv");
        assert_eq!(file_leaf("D:\\Media\\TV\\S01E01.mkv"), "S01E01.mkv");
        assert_eq!(file_leaf("plain.mp3"), "plain.mp3");
    }

    #[test]
    fn id_and_key_validation() {
        assert!(is_valid_id("12345"));
        assert!(!is_valid_id(""));
        assert!(!is_valid_id("12/../3"));
        assert!(!is_valid_id("1a"));
        assert!(is_valid_part_key("/library/parts/10/160/file.mkv"));
        assert!(!is_valid_part_key("/library/parts/../../x"));
        assert!(!is_valid_part_key("http://evil/x"));
        assert!(!is_valid_part_key("/other/path"));
        assert!(!is_valid_part_key("/library/parts/1?X-Plex-Token=a"));
        assert!(!is_valid_part_key("/library/parts/%2e%2e/%2E%2e/sections"));
        assert!(!is_valid_part_key("/library/parts/1%2fsecret"));
        assert!(!is_valid_part_key("/library/parts/1%5Csecret"));
        assert!(!is_valid_part_key("/library/parts/1%zz"));
        assert!(!is_valid_part_key("/library/parts/1%"));
        assert!(is_valid_part_key("/library/parts/1/2/My%20Movie%20%281999%29.mkv"));
    }

    #[test]
    fn subdir_normalisation() {
        let root = std::path::Path::new("/downloads");
        assert_eq!(normalize_subdir(root, "").unwrap(), "");
        assert_eq!(normalize_subdir(root, "  ").unwrap(), "");
        assert_eq!(normalize_subdir(root, "/downloads").unwrap(), "");
        assert_eq!(normalize_subdir(root, "/downloads/").unwrap(), "");
        assert_eq!(normalize_subdir(root, "/downloads/tv-shows").unwrap(), "tv-shows");
        assert_eq!(normalize_subdir(root, "tv-shows/").unwrap(), "tv-shows");
        assert_eq!(normalize_subdir(root, "./a//b").unwrap(), "a/b");
        assert!(normalize_subdir(root, "../etc").is_err());
        assert!(normalize_subdir(root, "a/../../etc").is_err());
        assert!(normalize_subdir(root, "/etc").is_err());
        assert!(normalize_subdir(root, "/downloads/../etc").is_err());
        assert!(normalize_subdir(root, "/downloadsX").is_err());
        assert!(normalize_subdir(root, "bad\u{0}name").is_err());
        assert!(normalize_subdir(root, "incomplete").is_err());
        assert!(normalize_subdir(root, "/downloads/Incomplete/movies").is_err());
        assert_eq!(normalize_subdir(root, "movies/incomplete").unwrap(), "movies/incomplete");
    }

    #[test]
    fn byte_size_formats() {
        assert_eq!(byte_size(0), "0.0 B");
        assert_eq!(byte_size(1023), "1023.0 B");
        assert_eq!(byte_size(1024), "1.0 KB");
        assert_eq!(byte_size(1536), "1.5 KB");
        assert_eq!(byte_size(5 * 1024 * 1024 * 1024), "5.0 GB");
    }
}
