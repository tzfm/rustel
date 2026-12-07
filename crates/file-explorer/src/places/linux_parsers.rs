//! Pure-Rust, zero-unsafe, bounded parsers for Linux desktop sidebar files:
//! - XDG `user-dirs.dirs`
//! - GTK / GNOME / XFCE / Cinnamon / MATE `~/.config/gtk-3.0/bookmarks`
//! - KDE Plasma Dolphin `~/.local/share/user-places.xbel`
//! - `/proc/self/mountinfo` external/mounted volumes
//!
//! Compiles and is tested on all platforms (Linux, macOS, Windows, Miri).

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

/// Parsed XDG standard directory entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedPlace {
    pub label: String,
    pub path: PathBuf,
    pub is_network: bool,
}

/// Parse `~/.config/user-dirs.dirs`, resolving `$HOME` / `${HOME}` and skipping
/// entries disabled by pointing directly at `$HOME`.
pub fn parse_xdg_user_dirs(text: &str, home: &Path) -> Vec<ParsedPlace> {
    const KEYS: [(&str, &str); 6] = [
        ("XDG_DESKTOP_DIR", "Desktop"),
        ("XDG_DOCUMENTS_DIR", "Documents"),
        ("XDG_DOWNLOAD_DIR", "Downloads"),
        ("XDG_MUSIC_DIR", "Music"),
        ("XDG_PICTURES_DIR", "Pictures"),
        ("XDG_VIDEOS_DIR", "Videos"),
    ];

    let home_str = home.to_string_lossy();
    let mut found: Vec<(&str, PathBuf)> = Vec::new();

    for line in text.lines().take(256) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let Some((_, label)) = KEYS.iter().find(|(k, _)| *k == key) else {
            continue;
        };
        let unquoted = unquote_shell_value(val.trim());
        let expanded = expand_home_var(&unquoted, &home_str);
        let path = PathBuf::from(expanded.trim_end_matches('/'));
        if path.as_os_str().is_empty() || path == home {
            continue;
        }
        found.push((label, path));
    }

    // Return in canonical order (Desktop, Documents, Downloads, Music, Pictures, Videos).
    let mut out = Vec::new();
    for (_, label) in KEYS {
        if let Some((_, path)) = found.iter().find(|(l, _)| *l == label) {
            out.push(ParsedPlace {
                label: label.to_owned(),
                path: path.clone(),
                is_network: false,
            });
        }
    }
    out
}

/// Parse `~/.config/gtk-3.0/bookmarks` (or `~/.gtk-bookmarks`).
/// Only accepts `file://` URIs so virtual GVFS mounts (`smb://`, `sftp://`, `trash://`)
/// never block or fail in filesystem operations.
pub fn parse_gtk_bookmarks(text: &str) -> Vec<ParsedPlace> {
    let mut out = Vec::new();
    for line in text.lines().take(256) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (uri, custom_label) = match trimmed.split_once(char::is_whitespace) {
            Some((u, rest)) => (u, Some(rest.trim()).filter(|s| !s.is_empty())),
            None => (trimmed, None),
        };
        let Some(path) = parse_file_uri(uri) else {
            continue;
        };
        let label = custom_label.map(str::to_owned).unwrap_or_else(|| {
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("/")
                .to_owned()
        });
        out.push(ParsedPlace {
            label,
            path,
            is_network: false,
        });
    }
    out
}

/// Parse KDE Plasma Dolphin `~/.local/share/user-places.xbel` with a bounded,
/// zero-dependency XML tag scanner.
pub fn parse_kde_xbel(xml: &str) -> Vec<ParsedPlace> {
    let mut out = Vec::new();
    let mut rest = xml;

    while out.len() < 128 {
        let Some(start) = rest.find("<bookmark") else {
            break;
        };
        rest = &rest[start + "<bookmark".len()..];
        // Guard against `<bookmarks>` or other tag prefixes.
        let Some(next_byte) = rest.as_bytes().first().copied() else {
            break;
        };
        if !matches!(next_byte, b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/') {
            continue;
        }
        let Some(open_end) = rest.find('>') else {
            break;
        };
        let attrs = &rest[..open_end];
        rest = &rest[open_end + 1..];
        let body = if attrs.trim_end().ends_with('/') {
            // Self-closing `<bookmark href="..."/>` — do not swallow subsequent elements!
            ""
        } else {
            let Some(close_idx) = rest.find("</bookmark>") else {
                break;
            };
            let b = &rest[..close_idx];
            rest = &rest[close_idx + "</bookmark>".len()..];
            b
        };

        // Skip hidden Dolphin places.
        if body.contains("<IsHidden>true</IsHidden>") || body.contains("<isHidden>true</isHidden>")
        {
            continue;
        }
        let Some(raw_href) = extract_xml_attr(attrs, "href") else {
            continue;
        };
        let href = decode_xml_entities(raw_href);
        let Some(path) = parse_file_uri(&href) else {
            continue;
        };
        let title = extract_xml_tag_text(body, "title")
            .map(decode_xml_entities)
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("/")
                    .to_owned()
            });
        out.push(ParsedPlace {
            label: title,
            path,
            is_network: false,
        });
    }
    out
}

/// Parse `/proc/self/mountinfo` for mounted volumes under `/run/media/<user>`,
/// `/media/<user>`, `/media`, or `/mnt`. Network/FUSE filesystems are marked
/// `is_network = true` so discovery never calls blocking `stat()` on them.
pub fn parse_linux_mountinfo(text: &str, user: Option<&str>) -> Vec<ParsedPlace> {
    let run_media_user = user.map(|u| format!("/run/media/{u}/"));
    let media_user = user.map(|u| format!("/media/{u}/"));

    let mut out = Vec::new();
    for line in text.lines().take(512) {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let fields: Vec<&str> = left.split(' ').collect();
        if fields.len() < 5 {
            continue;
        }
        let mount_point = unescape_mountinfo_path(fields[4]);
        let fs_type = right.split(' ').next().unwrap_or("");

        let interesting = run_media_user
            .as_deref()
            .is_some_and(|p| mount_point.starts_with(p))
            || media_user
                .as_deref()
                .is_some_and(|p| mount_point.starts_with(p))
            || mount_point.starts_with("/media/")
            || mount_point.starts_with("/mnt/");
        if !interesting {
            continue;
        }

        let is_network = matches!(
            fs_type,
            "nfs" | "nfs4" | "cifs" | "smb3" | "fuse.sshfs" | "fuse.gvfsd-fuse" | "autofs"
        );
        let path = PathBuf::from(&mount_point);
        let label = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&mount_point)
            .to_owned();
        out.push(ParsedPlace {
            label,
            path,
            is_network,
        });
    }
    out
}

/// Parse a `file://` URI (ignoring remote hosts other than `localhost`) with percent-decoding.
pub fn parse_file_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path_part = if rest.starts_with('/') {
        rest
    } else {
        let after_local = rest.strip_prefix("localhost/")?;
        return Some(PathBuf::from(format!("/{}", percent_decode(after_local))));
    };
    let decoded = percent_decode(path_part);
    if decoded.is_empty() {
        return None;
    }
    Some(PathBuf::from(decoded))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn unquote_shell_value(raw: &str) -> String {
    let inner = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(raw);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(next) = chars.next()
        {
            out.push(next);
            continue;
        }
        out.push(c);
    }
    out
}

fn expand_home_var(value: &str, home: &str) -> String {
    if let Some(rest) = value.strip_prefix("$HOME") {
        format!("{home}{rest}")
    } else if let Some(rest) = value.strip_prefix("${HOME}") {
        format!("{home}{rest}")
    } else {
        value.to_owned()
    }
}

fn extract_xml_attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=");
    let idx = attrs.find(&needle)?;
    let after = attrs[idx + needle.len()..].trim_start();
    let quote = after.as_bytes().first().copied()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let rest = &after[1..];
    let end = rest.find(char::from(quote))?;
    Some(&rest[..end])
}

fn extract_xml_tag_text<'a>(body: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let start = body.find(&open)?;
    let after_open = &body[start + open.len()..];
    let gt = after_open.find('>')?;
    let content = &after_open[gt + 1..];
    let end = content.find(&close)?;
    Some(&content[..end])
}

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        let Some(semi) = rest.find(';') else {
            out.push('&');
            break;
        };
        let entity = &rest[..semi];
        rest = &rest[semi + 1..];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            num if num.starts_with("#x") || num.starts_with("#X") => {
                if let Ok(cp) = u32::from_str_radix(&num[2..], 16)
                    && let Some(ch) = char::from_u32(cp)
                {
                    out.push(ch);
                }
            }
            num if num.starts_with('#') => {
                if let Ok(cp) = num[1..].parse::<u32>()
                    && let Some(ch) = char::from_u32(cp)
                {
                    out.push(ch);
                }
            }
            other => {
                out.push('&');
                out.push_str(other);
                out.push(';');
            }
        }
    }
    out.push_str(rest);
    out
}

fn unescape_mountinfo_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4].iter().all(|b| matches!(b, b'0'..=b'7'))
            && let Ok(val) = u8::from_str_radix(&raw[i + 1..i + 4], 8)
        {
            out.push(val);
            i += 4;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
