use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

fn main() {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let out_dir = env::var("OUT_DIR").expect("OUT_DIR");
    let manifest = Path::new(&manifest_dir);
    let out = Path::new(&out_dir);

    emit_voicing_dicts(manifest, out);
    emit_voicing_registry(manifest, out);
    emit_scale_index(manifest, out);
}

fn emit_voicing_registry(manifest: &Path, out: &Path) {
    let path = manifest.join("assets/voicing-registry.json");
    println!("cargo:rerun-if-changed={}", path.display());
    let src = fs::read(&path).expect("read assets/voicing-registry.json");
    let mut minified = Vec::with_capacity(src.len());
    let mut in_string = false;
    let mut escaped = false;
    for &b in &src {
        if in_string {
            minified.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else if b == b'"' {
            in_string = true;
            minified.push(b);
        } else if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            minified.push(b);
        }
    }
    fs::write(out.join("voicing-registry.min.json"), minified)
        .expect("write voicing-registry.min.json");
}

fn emit_voicing_dicts(manifest: &Path, out: &Path) {
    let path = manifest.join("assets/voicing-dicts.json");
    println!("cargo:rerun-if-changed={}", path.display());
    let src = fs::read_to_string(&path).expect("read assets/voicing-dicts.json");
    let mut p = JsonParser::new(src.as_bytes());
    let (default_name, dicts) = p.parse_voicing_root();

    let mut code = String::with_capacity(src.len() * 2);
    writeln!(
        code,
        "pub(super) const PINNED_DEFAULT: &str = {default_name:?};"
    )
    .expect("format");
    writeln!(
        code,
        "pub(super) type DictEntry = (&'static str, &'static [&'static [f64]]);"
    )
    .expect("format");
    writeln!(
        code,
        "pub(super) const PINNED_VOICING_DICTS: &[(&str, &[DictEntry])] = &["
    )
    .expect("format");
    for (dict_name, symbols) in &dicts {
        writeln!(code, "    ({dict_name:?}, &[").expect("format");
        for (symbol, voicings) in symbols {
            write!(code, "        ({symbol:?}, &[").expect("format");
            for voicing in voicings {
                write!(code, "&[").expect("format");
                for (i, n) in voicing.iter().enumerate() {
                    if i > 0 {
                        write!(code, ", ").expect("format");
                    }
                    write!(code, "{n:?}").expect("format");
                }
                write!(code, "], ").expect("format");
            }
            writeln!(code, "]),").expect("format");
        }
        writeln!(code, "    ]),").expect("format");
    }
    writeln!(code, "];").expect("format");
    fs::write(out.join("voicing_dicts_table.rs"), code).expect("write voicing_dicts_table.rs");
}

fn emit_scale_index(manifest: &Path, out: &Path) {
    let path = manifest.join("src/tonaljs_scales.rs");
    println!("cargo:rerun-if-changed={}", path.display());
    let src = fs::read_to_string(&path).expect("read src/tonaljs_scales.rs");
    let start = src
        .find("pub const SCALE_DICTIONARY:")
        .expect("SCALE_DICTIONARY start");
    let body_start = src[start..].find("= &[").expect("SCALE_DICTIONARY body") + start + 4;
    let body_end = src[body_start..].find("];").expect("SCALE_DICTIONARY end") + body_start;
    let body = &src[body_start..body_end];

    let mut entries: BTreeMap<String, usize> = BTreeMap::new();
    let mut idx = 0usize;
    for line in body.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('(') {
            continue;
        }
        // Row format: ("name", &["alias1", ...], &["1P", ...]),
        let mut p = JsonParser::new(trimmed.as_bytes());
        p.expect(b'(');
        let name = p.parse_string();
        entries.entry(name).or_insert(idx);
        p.expect(b',');
        p.skip_ws();
        p.expect(b'&');
        p.expect(b'[');
        p.skip_ws();
        while !p.peek_is(b']') {
            let alias = p.parse_string();
            entries.entry(alias).or_insert(idx);
            p.skip_ws();
            if p.peek_is(b',') {
                p.pos += 1;
                p.skip_ws();
            }
        }
        idx += 1;
    }
    assert!(idx > 50, "expected SCALE_DICTIONARY entries, found {idx}");

    let mut code = String::with_capacity(entries.len() * 32);
    writeln!(
        code,
        "pub(super) const SCALE_NAME_INDEX: &[(&str, usize)] = &["
    )
    .expect("format");
    for (name, index) in &entries {
        writeln!(code, "    ({name:?}, {index}),").expect("format");
    }
    writeln!(code, "];").expect("format");
    fs::write(out.join("scale_index_table.rs"), code).expect("write scale_index_table.rs");
}

type VoicingDictMap = BTreeMap<String, Vec<Vec<f64>>>;

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek_is(&self, b: u8) -> bool {
        self.pos < self.bytes.len() && self.bytes[self.pos] == b
    }

    fn expect(&mut self, b: u8) {
        self.skip_ws();
        assert!(
            self.pos < self.bytes.len() && self.bytes[self.pos] == b,
            "expected {:?} at byte {}",
            b as char,
            self.pos
        );
        self.pos += 1;
    }

    fn parse_string(&mut self) -> String {
        self.expect(b'"');
        let mut out = Vec::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return String::from_utf8(out).expect("utf8 string literal");
            }
            if b == b'\\' {
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push(b'"'),
                    b'\\' => out.push(b'\\'),
                    b'/' => out.push(b'/'),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    other => panic!("unexpected escape \\{}", other as char),
                }
            } else {
                out.push(b);
            }
        }
        panic!("unterminated string");
    }

    fn parse_f64(&mut self) -> f64 {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
            )
        {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).expect("utf8 number");
        s.parse::<f64>().expect("valid f64")
    }

    fn parse_voicing_root(&mut self) -> (String, BTreeMap<String, VoicingDictMap>) {
        self.expect(b'{');
        let mut default_name = None;
        let mut dicts = None;
        self.skip_ws();
        while !self.peek_is(b'}') {
            let key = self.parse_string();
            self.expect(b':');
            match key.as_str() {
                "comment" => {
                    let _ = self.parse_string();
                }
                "default" => {
                    default_name = Some(self.parse_string());
                }
                "dicts" => {
                    dicts = Some(self.parse_dicts_map());
                }
                other => panic!("unexpected top-level key in voicing-dicts.json: {other}"),
            }
            self.skip_ws();
            if self.peek_is(b',') {
                self.pos += 1;
                self.skip_ws();
            }
        }
        self.expect(b'}');
        (
            default_name.expect("default dict name"),
            dicts.expect("dicts object"),
        )
    }

    fn parse_dicts_map(&mut self) -> BTreeMap<String, VoicingDictMap> {
        self.expect(b'{');
        let mut out = BTreeMap::new();
        self.skip_ws();
        while !self.peek_is(b'}') {
            let name = self.parse_string();
            self.expect(b':');
            let symbols = self.parse_symbols_map();
            out.insert(name, symbols);
            self.skip_ws();
            if self.peek_is(b',') {
                self.pos += 1;
                self.skip_ws();
            }
        }
        self.expect(b'}');
        out
    }

    fn parse_symbols_map(&mut self) -> VoicingDictMap {
        self.expect(b'{');
        let mut out = BTreeMap::new();
        self.skip_ws();
        while !self.peek_is(b'}') {
            let symbol = self.parse_string();
            self.expect(b':');
            let voicings = self.parse_voicing_list();
            out.insert(symbol, voicings);
            self.skip_ws();
            if self.peek_is(b',') {
                self.pos += 1;
                self.skip_ws();
            }
        }
        self.expect(b'}');
        out
    }

    fn parse_voicing_list(&mut self) -> Vec<Vec<f64>> {
        self.expect(b'[');
        let mut out = Vec::new();
        self.skip_ws();
        while !self.peek_is(b']') {
            self.expect(b'[');
            let mut notes = Vec::new();
            self.skip_ws();
            while !self.peek_is(b']') {
                notes.push(self.parse_f64());
                self.skip_ws();
                if self.peek_is(b',') {
                    self.pos += 1;
                    self.skip_ws();
                }
            }
            self.expect(b']');
            out.push(notes);
            self.skip_ws();
            if self.peek_is(b',') {
                self.pos += 1;
                self.skip_ws();
            }
        }
        self.expect(b']');
        out
    }
}
