//! Grok Build 2.x workflow metadata. Never import a JS module to check its header:
//! a top-level statement can execute even if nobody calls the default export.

use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;

pub(super) fn is_valid_name(name: &str) -> bool {
    if name.len() > 64
        || !name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
    {
        return false;
    }
    !matches!(
        name,
        "readme"
            | "deep-research"
            | "workflow"
            | "workflows"
            | "create-workflow"
            | "migrate-workflow"
            | "list"
            | "runs"
            | "stop"
            | "resume"
            | "con"
            | "prn"
            | "aux"
            | "nul"
    ) && !matches!(
        name.as_bytes(),
        [b'c', b'o', b'm', b'1'..=b'9'] | [b'l', b'p', b't', b'1'..=b'9']
    )
}

pub(super) fn sanitize(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.contains("..") || raw.contains(['/', '\\']) {
        return Err("invalid workflow name".into());
    }
    let stem = raw
        .rsplit_once('.')
        .filter(|(_, extension)| {
            extension.eq_ignore_ascii_case("js") || extension.eq_ignore_ascii_case("rhai")
        })
        .map_or(raw, |(stem, _)| stem);
    let mut name = String::new();
    for c in stem.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c.to_ascii_lowercase());
        } else if c.is_whitespace() || matches!(c, '.' | '_' | '-') {
            if !name.is_empty() && !name.ends_with('-') {
                name.push('-');
            }
        } else {
            return Err("invalid workflow name".into());
        }
    }
    if name.ends_with('-') {
        name.pop();
    }
    if !is_valid_name(&name) {
        return Err("invalid workflow name".into());
    }
    Ok(name)
}

pub(super) fn template(name: &str) -> String {
    include_str!("template.js.txt").replace("__WORKFLOW_NAME__", name)
}

pub(super) fn valid_metadata(path: &Path, name: &str) -> bool {
    if !is_valid_name(name)
        || path.file_stem().and_then(|s| s.to_str()) != Some(name)
        || !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("js"))
    {
        return false;
    }
    // Bound work on malformed headers and files with no line breaks. Decode only
    // complete header lines, as a UTF-8 character in the body can straddle the cap.
    let mut bytes = Vec::new();
    let Ok(file) = File::open(path) else {
        return false;
    };
    if file.take(128 * 1024).read_to_end(&mut bytes).is_err() {
        return false;
    }
    parse_header(&bytes, name) == Some(())
}

fn parse_header(bytes: &[u8], name: &str) -> Option<()> {
    let mut lines = bytes
        .split(|&b| b == b'\n')
        .map(|b| std::str::from_utf8(b.strip_suffix(b"\r").unwrap_or(b)).ok());
    let mut shebang = false;
    loop {
        let line = lines.next()??;
        if line == "/**" {
            break;
        }
        if !shebang && line.starts_with("#!") {
            shebang = true;
        } else if !line.trim().is_empty() {
            return None;
        }
    }
    if lines.next()??.strip_prefix(" *")?.trim() != "---" {
        return None;
    }
    let mut keys = HashSet::new();
    let mut phases = HashSet::new();
    loop {
        let line = lines.next()??.strip_prefix(" *")?.trim();
        if line == "---" {
            break;
        }
        if line.contains("*/") {
            return None;
        }
        let (key, value) = line.split_once(':')?;
        let value = value.trim();
        if key != "phase" && !keys.insert(key) {
            return None;
        }
        match key {
            "name" if value == name => {}
            "description" if !value.is_empty() && value.len() <= 1024 => {}
            "when_to_use" if value.len() <= 2048 => {}
            "phase" => {
                let title = value
                    .split_once(" --")
                    .map_or(value, |(title, _)| title.trim());
                if title.is_empty()
                    || title.starts_with("--")
                    || !phases.insert(title)
                    || phases.len() > 64
                {
                    return None;
                }
            }
            _ => return None,
        }
    }
    (lines.next()?? == " */" && keys.contains("name") && keys.contains("description")).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_ascii_names_only() {
        assert_eq!(
            sanitize(" __My_-  Review.test.RHAI ").unwrap(),
            "my-review-test"
        );
        assert_eq!(sanitize("New File.Js").unwrap(), "new-file");
        assert_eq!(sanitize(&"x".repeat(64)).unwrap().len(), 64);
        assert!(sanitize(&"x".repeat(65)).is_err());
        for invalid in [
            "",
            "..",
            "../demo",
            "a..b",
            "a\\b",
            "a/b",
            "K.js",
            "a!b",
            "README",
            "Deep_Research.js",
            "workflow",
            "create-workflow",
            "migrate-workflow",
            "runs",
            "stop",
            "list",
            "resume",
            "LPT1",
            "com9",
            "con",
            "aux",
            "nul",
            "prn",
        ] {
            assert!(sanitize(invalid).is_err(), "{invalid}");
        }
        for invalid in ["Upper", "x--y", "-x", "x-", "x_y"] {
            assert!(!is_valid_name(invalid), "{invalid}");
        }
    }

    #[test]
    fn checks_header_without_parsing_or_running_body() {
        let body = template("audit");
        assert_eq!(body.matches("host.agent(").count(), 1);
        assert!(body.contains("readonly: true"));
        assert!(parse_header(body.as_bytes(), "audit").is_some());
        // Test the actual checkout above, then construct explicit LF and
        // CRLF fixtures even when Git checked the template out with CRLF.
        let body = body.replace("\r\n", "\n");
        let header = body.split_once("\n\n").unwrap().0.replace('\n', "\r\n");
        let source =
            format!("\n#!/usr/bin/env grok\r\n{header}\r\nthrow new Error('do not import me')");
        assert!(parse_header(source.as_bytes(), "audit").is_some());
        assert!(parse_header(source.as_bytes(), "other").is_none());
        for prefix in ["// @ts-check\n", "#!a\n#!b\n", "import 'test'\n"] {
            assert!(parse_header(format!("{prefix}{body}").as_bytes(), "audit").is_none());
        }
        for broken in [
            body.replace(" * ---", " ---"),
            body.replace(" */", ""),
            body.replace(" * name: audit\n", ""),
            body.replace("description:", "unknown:"),
            body.replace(" * phase:", " * description: abc\n * phase:"),
            body.replace("Inspect", "*/"),
            body.replace(" * phase:", " * phase: Inspect\n * phase:"),
        ] {
            assert!(parse_header(broken.as_bytes(), "audit").is_none());
        }
    }

    #[test]
    fn enforces_byte_lengths_and_phase_limits() {
        let valid = |desc: &str, help: usize, count: usize| {
            let phases = (0..count)
                .map(|i| format!(" * phase: Phase {i}\n"))
                .collect::<String>();
            let header = format!("/**\n * ---\n * name: demo\n * description: {desc}\n * when_to_use: {}\n{phases} * ---\n */", "x".repeat(help));
            parse_header(header.as_bytes(), "demo").is_some()
        };
        assert!(valid(&"é".repeat(512), 2048, 64));
        assert!(!valid(&"é".repeat(513), 20, 0));
        assert!(!valid(" ", 0, 0));
        assert!(!valid("x", 2049, 0));
        assert!(!valid("x", 0, 65));
    }
}
