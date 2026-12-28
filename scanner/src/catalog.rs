use std::collections::HashSet;
use std::io::{self, Error, ErrorKind};

#[derive(Clone, Debug)]
pub struct Program {
    pub name: String,
    pub category: String,
    pub url: String,
    pub update: String,
    pub archived: bool,
    pub mirror: Option<String>,
}

#[derive(Default)]
struct Section {
    name: Option<String>,
    category: Option<String>,
    url: Option<String>,
    update: Option<String>,
    archived: Option<bool>,
    mirror: Option<String>,
}

fn invalid(line: usize, message: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorKind::InvalidData,
        format!("catalog line {line}: {message}"),
    )
}

fn before_comment(line: &str) -> &str {
    line.split_once('#').map_or(line, |(text, _)| text).trim()
}

// Only single-line, printable values are meaningful in this catalog. A '#'
// starts a comment only after the closing quote, never inside a string.
fn quoted(input: &str) -> Result<String, &'static str> {
    let mut chars = input.chars();
    let Some(quote @ ('\'' | '"')) = chars.next() else {
        return Err("expected a quoted string");
    };
    let mut value = String::new();
    while let Some(c) = chars.next() {
        if c == quote {
            if !before_comment(chars.as_str()).is_empty() {
                return Err("unexpected text after string");
            }
            if value.is_empty() || value.trim() != value {
                return Err("expected nonempty text without surrounding whitespace");
            }
            return Ok(value);
        }
        let c = if quote == '"' && c == '\\' {
            match chars.next() {
                Some(c @ ('"' | '\\')) => c,
                Some(kind @ ('u' | 'U')) => {
                    let mut code = 0;
                    for _ in 0..if kind == 'u' { 4 } else { 8 } {
                        let digit = chars
                            .next()
                            .and_then(|c| c.to_digit(16))
                            .ok_or("invalid Unicode escape")?;
                        code = code * 16 + digit;
                    }
                    char::from_u32(code).ok_or("invalid Unicode scalar")?
                }
                _ => return Err("invalid or non-printing escape"),
            }
        } else {
            c
        };
        if c.is_control() {
            return Err("control character in string");
        }
        value.push(c);
    }
    Err("unterminated string")
}

fn repository_url(url: &str) -> bool {
    let Some((host, path)) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .and_then(|s| s.split_once('/'))
    else {
        return false;
    };
    !host.is_empty()
        && !host.starts_with(':')
        && !host.contains('@')
        && !path.trim_matches('/').is_empty()
        && !url.contains(['?', '#', '\\', '"', '<', '>'])
        && !url.contains(char::is_whitespace)
}

impl Section {
    fn set(&mut self, key: &str, input: &str) -> Result<(), &'static str> {
        let slot = match key {
            "name" => &mut self.name,
            "category" => &mut self.category,
            "url" => &mut self.url,
            "update" => &mut self.update,
            "mirror" => &mut self.mirror,
            "archived" => {
                if self.archived.is_some() {
                    return Err("duplicate field");
                }
                self.archived = Some(
                    before_comment(input)
                        .parse()
                        .map_err(|_| "expected true or false")?,
                );
                return Ok(());
            }
            _ => return Err("unknown field"),
        };
        if slot.is_some() {
            return Err("duplicate field");
        }
        let value = quoted(input)?;
        match key {
            "name"
                if value.starts_with('.')
                    || !value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b" ._+-".contains(&b)) =>
            {
                return Err("unsafe project name for URL path");
            }
            "url" | "mirror" if !repository_url(&value) => {
                return Err("expected an HTTP(S) repository URL");
            }
            "update" if !matches!(value.as_str(), "commit" | "daily" | "weekly") => {
                return Err("expected commit, daily or weekly");
            }
            _ => {}
        }
        *slot = Some(value);
        Ok(())
    }

    fn finish(self, line: usize) -> io::Result<Program> {
        Ok(Program {
            name: self.name.ok_or_else(|| invalid(line, "missing name"))?,
            category: self
                .category
                .ok_or_else(|| invalid(line, "missing category"))?,
            url: self.url.ok_or_else(|| invalid(line, "missing url"))?,
            update: self.update.ok_or_else(|| invalid(line, "missing update"))?,
            archived: self.archived.unwrap_or(false),
            mirror: self.mirror,
        })
    }
}

pub fn parse(text: &str) -> io::Result<Vec<Program>> {
    let mut programs = Vec::new();
    let mut names = HashSet::new();
    let mut current: Option<(usize, Section)> = None;
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let raw = raw.trim();
        if raw.is_empty() || raw.starts_with('#') {
            continue;
        }
        if raw.starts_with('[') {
            let section = before_comment(raw)
                .strip_prefix("[[")
                .and_then(|s| s.strip_suffix("]]"))
                .map(str::trim);
            if section != Some("program") {
                return Err(invalid(line, "expected [[program]]"));
            }
            if let Some((start, entry)) = current.replace((line, Section::default())) {
                programs.push(entry.finish(start)?);
            }
            continue;
        }
        let (_, entry) = current
            .as_mut()
            .ok_or_else(|| invalid(line, "field outside [[program]]"))?;
        let (key, input) = raw
            .split_once('=')
            .ok_or_else(|| invalid(line, "expected key = value"))?;
        let key = key.trim_end();
        entry
            .set(key, input.trim_start())
            .map_err(|e| invalid(line, format_args!("{key}: {e}")))?;
        if key == "name" && !names.insert(entry.name.as_ref().unwrap().to_ascii_lowercase()) {
            return Err(invalid(line, "duplicate project name"));
        }
    }
    let (start, entry) = current.ok_or_else(|| invalid(1, "expected [[program]]"))?;
    programs.push(entry.finish(start)?);
    Ok(programs)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECORD: &str = "[[program]]\nname='pipes.sh'\ncategory='Tools'\nurl='https://example.org/pipes.git'\nupdate='commit'\n";

    #[test]
    fn comments_quotes_and_optional_fields_are_scoped_to_one_entry() {
        let text = r#"# comment
            [[ program ]] # group
            category = "C# and \"quotes\" = \u0410" # comment
            name = 'VS Code'
            update = "daily"
            archived = true # comment
            url = 'https://example.org/project'
            mirror = "https://other.example.org/project.git"
        "#;
        let entries = parse(&format!("{text}\n{RECORD}")).unwrap();
        assert_eq!(entries[0].category, "C# and \"quotes\" = А");
        assert_eq!(entries[0].name, "VS Code");
        assert_eq!(
            entries[0].mirror.as_deref(),
            Some("https://other.example.org/project.git")
        );
        assert!(entries[0].archived);
        assert_eq!(entries[1].name, "pipes.sh");
        assert!(entries[1].mirror.is_none());
        assert!(!entries[1].archived);
    }

    #[test]
    fn rejects_path_confusion_and_duplicate_names() {
        for name in [
            "",
            "..",
            "../x",
            "a/b",
            "a\\b",
            "a?b",
            "a#b",
            "%2F",
            " pipes.sh",
        ] {
            assert!(
                parse(&RECORD.replace("pipes.sh", name)).is_err(),
                "{name:?}"
            );
        }
        assert!(
            parse(&format!(
                "{RECORD}{}",
                RECORD.replace("pipes.sh", "PIPES.sh")
            ))
            .is_err()
        );
        assert!(parse(&RECORD.replace("'pipes.sh'", r#""a\u002fb""#)).is_err());
    }

    #[test]
    fn rejects_malformed_or_incomplete_sections() {
        for broken in [
            RECORD.replace("[[program]]", "[program]"),
            RECORD.replace("[[program]]", ""),
            RECORD.replace("'commit'", "'hourly'"),
            RECORD.replace("'commit'", "daily"),
            RECORD.replace("'Tools'", "'Tools' trailing"),
            RECORD.replace("'Tools'", "'Tools # unclosed"),
            RECORD.replace("'Tools'", r#""\uD800""#),
            RECORD.replace("https://", "file://"),
            format!("{RECORD}[[program]]"),
            format!("{RECORD}archived = 'true'"),
            format!("{RECORD}archived = false\narchived = true"),
            format!("{RECORD}name = 'different'"),
            format!("{RECORD}mirror = 'https:///missing-host'"),
            format!("{RECORD}unknown = 'value'"),
        ] {
            assert_eq!(
                parse(&broken).unwrap_err().kind(),
                ErrorKind::InvalidData,
                "{broken}"
            );
        }
    }
}
