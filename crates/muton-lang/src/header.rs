//! File header directive parser for muton scripts.
//!
//! Leading `//! muton:<key> <value>` comments at the top of a `.mtn` file
//! declare file-level metadata before the code body begins:
//!
//! ```muton
//! //! muton:version 0.1.0
//! //! muton:encoding utf-8
//! //! muton:boundary my.app.name
//! ```
//!
//! Scanning stops at the first non-blank, non-`//!` line (after an optional line-1 `#!` shebang),
//! so any `//!` comment appearing later in the file is treated as a regular comment and ignored.

use std::fmt;

use crate::ast::SpaceKind;

/// Parsed file-level header directives from the top of a muton script.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileHeader {
    /// Required minimum/compatible muton engine version (e.g. `"0.1.0"`).
    pub version: Option<String>,
    /// Normalized source encoding (`"utf-8"`, `"ascii"`, or `"latin1"`).
    pub encoding: Option<String>,
    /// Explicit file memory boundary name (e.g. `"my.app.name"`).
    pub boundary: Option<String>,
    /// File-level lock granularity flag (`//! muton:warding` or `//! muton:unwarded`, #25).
    pub warding: Option<SpaceKind>,
}

/// Error returned when parsing or validating file header directives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderError {
    pub line: usize,
    pub message: String,
}

impl HeaderError {
    pub fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line > 0 {
            write!(f, "HeaderError at line {}: {}", self.line, self.message)
        } else {
            write!(f, "HeaderError: {}", self.message)
        }
    }
}

impl std::error::Error for HeaderError {}

/// Parse `//! muton:...` header directives from the top of a UTF-8 source string.
pub fn parse_header_str(source: &str) -> Result<FileHeader, HeaderError> {
    let mut header = FileHeader::default();

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let line = if idx == 0 {
            raw_line.strip_prefix('\u{FEFF}').unwrap_or(raw_line)
        } else {
            raw_line
        };
        let trimmed = line.trim();

        if trimmed.is_empty() {
            continue;
        }
        if idx == 0 && trimmed.starts_with("#!") {
            continue;
        }

        let Some(rest) = trimmed.strip_prefix("//!") else {
            // Reached code body (or regular comment); stop scanning header directives.
            break;
        };

        let rest = rest.trim();
        let Some(directive) = rest.strip_prefix("muton:") else {
            // Plain `//!` doc comment inside the header section.
            continue;
        };

        let mut parts = directive.splitn(2, char::is_whitespace);
        let key = parts.next().unwrap_or("").trim();
        let value = parts.next().unwrap_or("").trim();

        if key.is_empty() {
            return Err(HeaderError::new(
                line_no,
                "missing directive name after 'muton:'",
            ));
        }

        // Value-less lock-granularity flags (#25): `//! muton:warding` / `//! muton:unwarded`
        if key == "warding" || key == "unwarded" {
            if !value.is_empty() {
                return Err(HeaderError::new(
                    line_no,
                    format!("header directive 'muton:{key}' does not take a value (got '{value}')"),
                ));
            }
            let flag = if key == "warding" {
                SpaceKind::Warding
            } else {
                SpaceKind::Unwarded
            };
            if let Some(prev) = header.warding {
                if prev == flag {
                    return Err(HeaderError::new(
                        line_no,
                        format!("duplicate header directive 'muton:{key}'"),
                    ));
                } else {
                    return Err(HeaderError::new(
                        line_no,
                        "cannot specify both 'muton:warding' and 'muton:unwarded'",
                    ));
                }
            }
            header.warding = Some(flag);
            continue;
        }

        if value.is_empty() {
            return Err(HeaderError::new(
                line_no,
                format!("missing value for header directive 'muton:{key}'"),
            ));
        }

        match key {
            "version" => {
                if header.version.is_some() {
                    return Err(HeaderError::new(
                        line_no,
                        "duplicate header directive 'muton:version'",
                    ));
                }
                parse_semver(value).ok_or_else(|| {
                    HeaderError::new(
                        line_no,
                        format!(
                            "invalid version '{value}' in 'muton:version' (expected MAJOR.MINOR.PATCH)"
                        ),
                    )
                })?;
                header.version = Some(value.to_string());
            }
            "encoding" | "codepage" => {
                if header.encoding.is_some() {
                    return Err(HeaderError::new(
                        line_no,
                        format!("duplicate header directive 'muton:{key}'"),
                    ));
                }
                let normalized = normalize_encoding(value).ok_or_else(|| {
                    HeaderError::new(
                        line_no,
                        format!(
                            "unsupported encoding '{value}' (supported: utf-8, ascii, latin1)"
                        ),
                    )
                })?;
                header.encoding = Some(normalized.to_string());
            }
            "boundary" => {
                if header.boundary.is_some() {
                    return Err(HeaderError::new(
                        line_no,
                        "duplicate header directive 'muton:boundary'",
                    ));
                }
                if !is_valid_boundary(value) {
                    return Err(HeaderError::new(
                        line_no,
                        format!(
                            "invalid boundary name '{value}' (expected dot-separated identifiers like 'my.app.name')"
                        ),
                    ));
                }
                header.boundary = Some(value.to_string());
            }
            other => {
                return Err(HeaderError::new(
                    line_no,
                    format!(
                        "unknown header directive 'muton:{other}' (supported: version, encoding, boundary, warding, unwarded)"
                    ),
                ));
            }
        }
    }

    Ok(header)
}

/// Detect `//! muton:encoding` from raw bytes, decode the file accordingly, and parse all header directives.
pub fn parse_header_bytes(raw_bytes: &[u8]) -> Result<(FileHeader, String), HeaderError> {
    let bytes = raw_bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw_bytes);
    let detected_encoding = prescan_encoding_bytes(bytes)?;

    let decoded = match detected_encoding.as_deref().unwrap_or("utf-8") {
        "utf-8" => std::str::from_utf8(bytes)
            .map(|s| s.to_string())
            .map_err(|e| HeaderError::new(0, format!("invalid UTF-8 source: {e}")))?,
        "ascii" => {
            if let Some((pos, b)) = bytes.iter().enumerate().find(|(_, b)| **b > 0x7F) {
                return Err(HeaderError::new(
                    0,
                    format!("invalid ASCII byte 0x{b:02X} at offset {pos}"),
                ));
            }
            std::str::from_utf8(bytes)
                .map(|s| s.to_string())
                .map_err(|e| HeaderError::new(0, format!("invalid ASCII source: {e}")))?
        }
        "latin1" => bytes.iter().map(|&b| b as char).collect::<String>(),
        other => {
            return Err(HeaderError::new(
                0,
                format!("unsupported encoding '{other}' (supported: utf-8, ascii, latin1)"),
            ));
        }
    };

    let header = parse_header_str(&decoded)?;
    Ok((header, decoded))
}

/// Verify that `engine_version` satisfies the script's declared `required` version.
///
/// Fails fast with `VersionMismatch` if the major version differs or if the script
/// requires a newer version than the running engine.
pub fn check_version_compatibility(
    required: &str,
    engine_version: &str,
) -> Result<(), HeaderError> {
    let req = parse_semver(required).ok_or_else(|| {
        HeaderError::new(
            0,
            format!("invalid required version '{required}' (expected MAJOR.MINOR.PATCH)"),
        )
    })?;
    let eng = parse_semver(engine_version).ok_or_else(|| {
        HeaderError::new(
            0,
            format!("invalid engine version '{engine_version}' (expected MAJOR.MINOR.PATCH)"),
        )
    })?;

    if req.0 != eng.0 || req > eng {
        return Err(HeaderError::new(
            0,
            format!(
                "VersionMismatch: script requires muton {required}, but running engine is {engine_version}"
            ),
        ));
    }
    Ok(())
}

fn prescan_encoding_bytes(bytes: &[u8]) -> Result<Option<String>, HeaderError> {
    for (idx, raw_line) in bytes.split(|&b| b == b'\n').enumerate() {
        let line_no = idx + 1;
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let trimmed = trim_ascii_bytes(line);
        if trimmed.is_empty() {
            continue;
        }
        if idx == 0 && trimmed.starts_with(b"#!") {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix(b"//!") else {
            break;
        };
        let rest = trim_ascii_bytes(rest);
        let Some(directive) = rest.strip_prefix(b"muton:") else {
            continue;
        };
        if let Ok(text) = std::str::from_utf8(directive) {
            let mut parts = text.splitn(2, char::is_whitespace);
            let key = parts.next().unwrap_or("").trim();
            let value = parts.next().unwrap_or("").trim();
            if key == "encoding" || key == "codepage" {
                if value.is_empty() {
                    return Err(HeaderError::new(
                        line_no,
                        format!("missing value for header directive 'muton:{key}'"),
                    ));
                }
                let normalized = normalize_encoding(value).ok_or_else(|| {
                    HeaderError::new(
                        line_no,
                        format!(
                            "unsupported encoding '{value}' (supported: utf-8, ascii, latin1)"
                        ),
                    )
                })?;
                return Ok(Some(normalized.to_string()));
            }
        }
    }
    Ok(None)
}

fn trim_ascii_bytes(mut bytes: &[u8]) -> &[u8] {
    while let Some((first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

fn normalize_encoding(raw: &str) -> Option<&'static str> {
    match raw.to_ascii_lowercase().as_str() {
        "utf-8" | "utf8" => Some("utf-8"),
        "ascii" | "us-ascii" => Some("ascii"),
        "latin1" | "latin-1" | "iso-8859-1" | "iso8859-1" => Some("latin1"),
        _ => None,
    }
}

fn parse_semver(s: &str) -> Option<(u64, u64, u64)> {
    // Strip optional pre-release/build suffix (e.g. 0.1.0-alpha) for base tuple comparison.
    let core = s.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn is_valid_boundary(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    s.split('.').all(|seg| {
        let mut chars = seg.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        (first.is_ascii_alphabetic() || first == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_full_valid_header() {
        let src = "\
//! muton:version 0.1.0
//! muton:encoding utf-8
//! muton:boundary my.app.name

var x = 1;
";
        let header = parse_header_str(src).unwrap();
        assert_eq!(header.version.as_deref(), Some("0.1.0"));
        assert_eq!(header.encoding.as_deref(), Some("utf-8"));
        assert_eq!(header.boundary.as_deref(), Some("my.app.name"));
    }

    #[test]
    fn ignores_directives_after_code_starts() {
        let src = "\
//! muton:version 0.1.0
var x = 1;
//! muton:version 9.9.9
//! muton:unknown foo
";
        let header = parse_header_str(src).unwrap();
        assert_eq!(header.version.as_deref(), Some("0.1.0"));
        assert_eq!(header.boundary, None);
    }

    #[test]
    fn rejects_unknown_directive_and_bad_boundary() {
        let err = parse_header_str("//! muton:author alice\nvar x = 1;\n").unwrap_err();
        assert!(err.message.contains("unknown header directive"));

        let err = parse_header_str("//! muton:boundary my..bad\nvar x = 1;\n").unwrap_err();
        assert!(err.message.contains("invalid boundary name"));
    }

    #[test]
    fn decodes_latin1_and_utf8_bom_bytes() {
        let mut latin1_bytes = b"//! muton:encoding latin1\nvar s = \"".to_vec();
        latin1_bytes.push(0xE9); // 'é' in ISO-8859-1
        latin1_bytes.extend_from_slice(b"\";\n");

        let (header, decoded) = parse_header_bytes(&latin1_bytes).unwrap();
        assert_eq!(header.encoding.as_deref(), Some("latin1"));
        assert!(decoded.contains("var s = \"é\";"));

        let mut bom_bytes = vec![0xEF, 0xBB, 0xBF];
        bom_bytes.extend_from_slice(b"//! muton:encoding utf-8\nvar ok = true;\n");
        let (header2, decoded2) = parse_header_bytes(&bom_bytes).unwrap();
        assert_eq!(header2.encoding.as_deref(), Some("utf-8"));
        assert!(decoded2.contains("var ok = true;"));
    }

    #[test]
    fn version_compatibility_checks() {
        assert!(check_version_compatibility("0.1.0", "0.1.0").is_ok());
        assert!(check_version_compatibility("0.1.0", "0.2.0").is_ok());

        let err = check_version_compatibility("0.2.0", "0.1.0").unwrap_err();
        assert!(err.message.contains("VersionMismatch"));

        let err = check_version_compatibility("1.0.0", "0.1.0").unwrap_err();
        assert!(err.message.contains("VersionMismatch"));
    }
}
