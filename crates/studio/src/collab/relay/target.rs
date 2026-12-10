//! Flok room links and names, and where they lead on the server.

use std::fmt;

use url::Url;

/// Default Flok pane target bound by Studio.
pub const DEFAULT_FLOK_TARGET: &str = "strudel";

/// Parsed connection details for a Flok collaborative session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FlokTarget {
    /// Full WebSocket URL including the `y-websocket` room path
    /// (e.g. `wss://flok.cc/doc/my-jam`).
    pub ws_url: String,
    /// Flok's evaluation channel (`wss://flok.cc/pubsub`); `None` for a
    /// bare `y-websocket` server, which has no such channel.
    pub pubsub_url: Option<String>,
    /// The room's page in the browser (`https://flok.cc/s/<room>`); `None`
    /// for a bare `y-websocket` server, which has no page.
    pub web_url: Option<String>,
    /// Room / session identifier (e.g. `my-jam`).
    pub room: String,
    /// Optional explicit Flok pane document ID (e.g. `"1"` or `"2"`).
    /// When `None`, the client selects an existing `"strudel"` pane or
    /// creates one once synced.
    pub doc_id: Option<String>,
    /// Target language name in Flok's `targets` map (defaults to `"strudel"`).
    pub target: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ParseTargetError {
    Empty,
    InvalidRoom(String),
    InvalidUrl(String),
    UnsupportedScheme(String),
    MissingRoom,
}

impl fmt::Display for ParseTargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "enter a Flok session name or link"),
            Self::InvalidRoom(room) => write!(
                f,
                "invalid Flok session name '{room}' (use letters, digits, '-' or '_')"
            ),
            Self::InvalidUrl(err) => write!(f, "invalid Flok URL: {err}"),
            Self::UnsupportedScheme(scheme) => {
                write!(
                    f,
                    "unsupported URL scheme '{scheme}' (use https, http, wss, or ws)"
                )
            }
            Self::MissingRoom => write!(
                f,
                "Flok link is missing a session name (expected /s/<name>)"
            ),
        }
    }
}

impl std::error::Error for ParseTargetError {}

/// Parse a Flok room name, browser session URL (`https://flok.cc/s/<room>`),
/// or direct `y-websocket` endpoint (`wss://host/doc/<room>` or `ws://...`).
/// A bare room name is a room on `server`, such as `https://flok.cc`.
pub fn parse_flok_target(server: &str, raw: &str) -> Result<FlokTarget, ParseTargetError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ParseTargetError::Empty);
    }

    if trimmed.contains("://") {
        return parse_url_target(trimmed);
    }

    // Support shorthand `flok.cc/s/my-jam` without explicit scheme.
    if trimmed.contains('/') {
        let with_scheme = if trimmed.starts_with("localhost")
            || trimmed.starts_with("127.0.0.1")
            || trimmed.starts_with("[::1]")
        {
            format!("http://{trimmed}")
        } else {
            format!("https://{trimmed}")
        };
        return parse_url_target(&with_scheme);
    }

    // A bare room name, optionally with `#doc=2`, is a room on the server.
    let room = trimmed.split_once('#').map_or(trimmed, |(room, _)| room);
    validate_room_name(room)?;
    parse_url_target(&format!(
        "{}/s/{trimmed}",
        server.trim().trim_end_matches('/')
    ))
}

fn parse_url_target(raw: &str) -> Result<FlokTarget, ParseTargetError> {
    let parsed = Url::parse(raw).map_err(|err| ParseTargetError::InvalidUrl(err.to_string()))?;
    let ws_scheme = match parsed.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        other => return Err(ParseTargetError::UnsupportedScheme(other.to_owned())),
    };
    let host = parsed
        .host_str()
        .ok_or_else(|| ParseTargetError::InvalidUrl("missing host".to_owned()))?;
    let host_port = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };

    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|seg| !seg.is_empty()).collect())
        .unwrap_or_default();

    let (ws_path, room, flok) = match segments.as_slice() {
        // Incomplete Flok paths without a room segment
        ["s"] | ["doc"] => return Err(ParseTargetError::MissingRoom),
        // Browser URL: https://flok.cc/s/<room>
        ["s", room] | ["s", room, ..] => {
            validate_room_name(room)?;
            (format!("/doc/{room}"), (*room).to_owned(), true)
        }
        // Direct Flok y-websocket URL: wss://flok.cc/doc/<room>
        ["doc", room] | ["doc", room, ..] => {
            validate_room_name(room)?;
            (format!("/doc/{room}"), (*room).to_owned(), true)
        }
        // Generic y-websocket URL: ws://host:1234/<room>
        [room] if matches!(parsed.scheme(), "ws" | "wss") => {
            validate_room_name(room)?;
            (format!("/{room}"), (*room).to_owned(), false)
        }
        // Bare host with room path under http(s), e.g. https://flok.cc/<room>
        [room] => {
            validate_room_name(room)?;
            (format!("/doc/{room}"), (*room).to_owned(), true)
        }
        _ => return Err(ParseTargetError::MissingRoom),
    };

    let doc_id = parsed
        .query_pairs()
        .find(|(k, _)| k == "doc" || k == "pane")
        .map(|(_, v)| v.into_owned())
        .or_else(|| parsed.fragment().and_then(extract_doc_id_from_kv))
        .filter(|id| !id.is_empty());

    Ok(FlokTarget {
        ws_url: format!("{ws_scheme}://{host_port}{ws_path}"),
        pubsub_url: flok.then(|| format!("{ws_scheme}://{host_port}/pubsub")),
        web_url: flok.then(|| {
            let scheme = if ws_scheme == "wss" { "https" } else { "http" };
            format!("{scheme}://{host_port}/s/{room}")
        }),
        room,
        doc_id,
        target: DEFAULT_FLOK_TARGET.to_owned(),
    })
}

fn extract_doc_id_from_kv(fragment: &str) -> Option<String> {
    for part in fragment.split('&') {
        if let Some((key, value)) = part.split_once('=')
            && matches!(key, "doc" | "pane")
            && !value.is_empty()
        {
            return Some(value.to_owned());
        }
    }
    None
}

fn validate_room_name(room: &str) -> Result<(), ParseTargetError> {
    if room.is_empty()
        || room.len() > 128
        || !room
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(ParseTargetError::InvalidRoom(room.to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_flok_https_url() {
        let target = parse_flok_target("https://flok.cc", "https://flok.cc/s/my-jam")
            .expect("valid flok URL");
        assert_eq!(target.ws_url, "wss://flok.cc/doc/my-jam");
        assert_eq!(target.room, "my-jam");
        assert_eq!(target.doc_id, None);
        assert_eq!(target.target, "strudel");
    }

    #[test]
    fn parses_bare_room_name_to_flok_cc() {
        let target =
            parse_flok_target("https://flok.cc", "late_night-01").expect("valid bare room");
        assert_eq!(target.ws_url, "wss://flok.cc/doc/late_night-01");
        assert_eq!(target.room, "late_night-01");
    }

    #[test]
    fn parses_custom_ws_server_and_explicit_doc_id() {
        let target =
            parse_flok_target("https://flok.cc", "ws://127.0.0.1:3000/doc/local-jam?doc=2")
                .expect("valid ws URL");
        assert_eq!(target.ws_url, "ws://127.0.0.1:3000/doc/local-jam");
        assert_eq!(target.room, "local-jam");
        assert_eq!(target.doc_id.as_deref(), Some("2"));

        let generic = parse_flok_target("https://flok.cc", "ws://127.0.0.1:1234/test-room")
            .expect("generic ws URL");
        assert_eq!(generic.ws_url, "ws://127.0.0.1:1234/test-room");
        assert_eq!(generic.room, "test-room");
    }

    #[test]
    fn parses_shorthand_host_path_and_fragment_doc() {
        let target = parse_flok_target("https://flok.cc", "flok.cc/s/synth-club#doc=3")
            .expect("valid shorthand with fragment");
        assert_eq!(target.ws_url, "wss://flok.cc/doc/synth-club");
        assert_eq!(target.room, "synth-club");
        assert_eq!(target.doc_id.as_deref(), Some("3"));
    }

    #[test]
    fn rejects_empty_and_invalid_inputs() {
        assert_eq!(
            parse_flok_target("https://flok.cc", "   "),
            Err(ParseTargetError::Empty)
        );
        assert!(matches!(
            parse_flok_target("https://flok.cc", "ftp://flok.cc/s/jam"),
            Err(ParseTargetError::UnsupportedScheme(_))
        ));
        assert!(matches!(
            parse_flok_target("https://flok.cc", "https://flok.cc/s/"),
            Err(ParseTargetError::MissingRoom)
        ));
        assert!(matches!(
            parse_flok_target("https://flok.cc", "bad room name"),
            Err(ParseTargetError::InvalidRoom(_))
        ));
    }
}
