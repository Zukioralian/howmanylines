// Each scope lives for exactly one subtree. The caller prunes ignored directories,
// so a match only needs to decide the current entry, never its ancestors.
#[derive(Default)]
pub(crate) struct Rules {
    scopes: Vec<Scope>,
}

struct Scope {
    dir: Box<str>,
    rules: Vec<Rule>,
}

impl Rules {
    pub(crate) fn push(&mut self, dir: &str, contents: &[u8]) {
        let contents = contents.strip_prefix(b"\xef\xbb\xbf").unwrap_or(contents);
        let rules = contents
            .split(|&b| b == b'\n')
            .filter_map(Rule::parse)
            .collect();
        self.scopes.push(Scope {
            dir: dir.into(),
            rules,
        });
    }

    pub(crate) fn pop(&mut self) {
        self.scopes.pop().expect("unbalanced .gitignore scopes");
    }

    pub(crate) fn ignored(&self, path: &str, is_dir: bool) -> bool {
        if self.scopes.is_empty() {
            return false;
        }
        let name = path.rsplit('/').next().unwrap().as_bytes();
        for scope in self.scopes.iter().rev() {
            let relative = if scope.dir.is_empty() {
                path
            } else if let Some(rest) = path
                .strip_prefix(&*scope.dir)
                .and_then(|s| s.strip_prefix('/'))
            {
                rest
            } else {
                continue;
            };
            for rule in scope.rules.iter().rev() {
                if rule.dir_only && !is_dir {
                    continue;
                }
                let target = if rule.anchored {
                    relative.as_bytes()
                } else {
                    name
                };
                if rule.pattern.matches(target) {
                    return !rule.negated;
                }
            }
        }
        false
    }
}

struct Rule {
    negated: bool,
    dir_only: bool,
    anchored: bool,
    pattern: Pattern,
}

impl Rule {
    fn parse(line: &[u8]) -> Option<Self> {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.starts_with(b"#") {
            return None;
        }
        let mut end = line.iter().rposition(|&b| b != b' ')? + 1;
        // An odd run of backslashes quotes the first trailing space only.
        if end < line.len()
            && line[..end]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count()
                % 2
                == 1
        {
            end += 1;
        }
        let line = &line[..end];
        let negated = line.starts_with(b"!");
        let line = line.strip_prefix(b"!").unwrap_or(line);
        let dir_only = line.ends_with(b"/");
        let line = line.strip_suffix(b"/").unwrap_or(line);
        let anchored = line.contains(&b'/');
        let line = line.strip_prefix(b"/").unwrap_or(line);
        if line.is_empty() {
            return None;
        }
        Some(Self {
            negated,
            dir_only,
            anchored,
            pattern: Pattern::compile(line)?,
        })
    }
}

enum Pattern {
    Literal(Box<[u8]>),
    Suffix(Box<[u8]>),
    Glob(Box<[Token]>),
}

enum Token {
    Byte(u8),
    Any,
    Class(Box<[bool; 256]>),
    Star,
    Globstar,
}

impl Pattern {
    fn compile(mut src: &[u8]) -> Option<Self> {
        let literal = |s: &[u8]| !s.iter().any(|b| matches!(b, b'*' | b'?' | b'[' | b'\\'));
        if literal(src) {
            return Some(Self::Literal(src.into()));
        }
        if let Some(suffix) = src.strip_prefix(b"*") {
            if literal(suffix) && !suffix.contains(&b'/') {
                return Some(Self::Suffix(suffix.into()));
            }
        }

        let mut tokens = Vec::new();
        while let Some((&byte, rest)) = src.split_first() {
            src = rest;
            tokens.push(match byte {
                b'\\' => Token::Byte(take(&mut src)?),
                b'?' => Token::Any,
                b'[' => Token::Class(class(&mut src)?),
                b'*' if matches!(
                    tokens.last(),
                    None | Some(Token::Byte(b'/')) | Some(Token::Globstar)
                ) && (src == b"*" || src.starts_with(b"*/")) =>
                {
                    src = src.strip_prefix(b"*/").unwrap_or_default();
                    Token::Globstar
                }
                b'*' => {
                    while let Some(rest) = src.strip_prefix(b"*") {
                        src = rest;
                    }
                    Token::Star
                }
                b => Token::Byte(b),
            });
        }
        Some(Self::Glob(tokens.into_boxed_slice()))
    }

    fn matches(&self, path: &[u8]) -> bool {
        match self {
            Self::Literal(bytes) => path == &**bytes,
            Self::Suffix(bytes) => path.ends_with(bytes) && !path.contains(&b'/'),
            Self::Glob(tokens) => glob(tokens, path),
        }
    }
}

// Keep only the most recent retry point of each kind: '*' can absorb another
// byte in this component, while '**/' can absorb another entire component.
// Neither recursion nor scratch allocations are needed, even for many stars.
fn glob(mut tokens: &[Token], mut path: &[u8]) -> bool {
    let mut star = None;
    let mut globstar = None;
    loop {
        match tokens.split_first() {
            Some((Token::Globstar, rest)) => {
                if rest.is_empty() {
                    return true;
                }
                globstar = Some((rest, path));
                tokens = rest;
                continue;
            }
            Some((Token::Star, rest)) => {
                star = Some((rest, path));
                tokens = rest;
                continue;
            }
            Some((token, rest)) if !path.is_empty() => {
                let b = path[0];
                let matched = match token {
                    Token::Byte(expected) => b == *expected,
                    Token::Any => b != b'/',
                    Token::Class(set) => set[b as usize],
                    _ => unreachable!(),
                };
                if matched {
                    if b == b'/' {
                        star = None;
                    }
                    tokens = rest;
                    path = &path[1..];
                    continue;
                }
            }
            None if path.is_empty() => return true,
            _ => {}
        }
        if let Some((rest, [b, tail @ ..])) = star.take() {
            if *b != b'/' {
                tokens = rest;
                path = tail;
                star = Some((rest, tail));
                continue;
            }
        }
        let Some((rest, text)) = globstar else {
            return false;
        };
        let Some(slash) = text.iter().position(|&b| b == b'/') else {
            return false;
        };
        tokens = rest;
        path = &text[slash + 1..];
        globstar = Some((tokens, path));
    }
}

fn take(src: &mut &[u8]) -> Option<u8> {
    let (&b, rest) = src.split_first()?;
    *src = rest;
    Some(b)
}

fn class_byte(src: &mut &[u8]) -> Option<u8> {
    match take(src)? {
        b'\\' => take(src),
        b => Some(b),
    }
}

fn class(src: &mut &[u8]) -> Option<Box<[bool; 256]>> {
    let negated = matches!(src.first(), Some(b'!' | b'^'));
    if negated {
        take(src)?;
    }
    let mut set = Box::new([negated; 256]);
    let mut first = true;
    while first || !src.starts_with(b"]") {
        first = false;
        if let Some(rest) = src.strip_prefix(b"[:") {
            let end = rest.windows(2).position(|w| w == b":]")?;
            let test: fn(&u8) -> bool = match &rest[..end] {
                b"alnum" => u8::is_ascii_alphanumeric,
                b"alpha" => u8::is_ascii_alphabetic,
                b"blank" => |b| matches!(b, b' ' | b'\t'),
                b"cntrl" => u8::is_ascii_control,
                b"digit" => u8::is_ascii_digit,
                b"graph" => u8::is_ascii_graphic,
                b"lower" => u8::is_ascii_lowercase,
                b"print" => |b| b.is_ascii_graphic() || *b == b' ',
                b"punct" => u8::is_ascii_punctuation,
                b"space" => |b| b.is_ascii_whitespace() || *b == 11,
                b"upper" => u8::is_ascii_uppercase,
                b"xdigit" => u8::is_ascii_hexdigit,
                _ => return None,
            };
            for b in 0u8..=127 {
                if test(&b) {
                    set[b as usize] = !negated;
                }
            }
            *src = &rest[end + 2..];
        } else {
            let start = class_byte(src)?;
            let end = if src.starts_with(b"-") && !src.starts_with(b"-]") {
                take(src)?;
                class_byte(src)?
            } else {
                start
            };
            for b in start..=end {
                set[b as usize] = !negated;
            }
        }
    }
    take(src)?;
    set[b'/' as usize] = false;
    Some(set)
}

#[cfg(test)]
mod tests {
    use super::Rules;

    #[test]
    fn nested_precedence_and_scope_boundaries() {
        let mut rules = Rules::default();
        rules.push("", b"*.rs\n!keep.rs\nkeep.rs\n");
        rules.push("a", b"!keep.rs\n/local\ncache/\n");
        rules.push("a/b", b"# empty scope\n");
        rules.pop();
        assert!(!rules.ignored("a/b/keep.rs", false));
        assert!(rules.ignored("ab/keep.rs", false));
        assert!(rules.ignored("a/local", false));
        assert!(!rules.ignored("a/b/local", false));
        assert!(rules.ignored("a/b/cache", true));
        assert!(!rules.ignored("a/b/cache", false));
        rules.pop();
        assert!(rules.ignored("a/b/keep.rs", false));
    }

    #[test]
    fn separators_and_globstar_backtracking() {
        let mut rules = Rules::default();
        rules.push("", b"/a*\nsrc/*.o\n**/x/**/b*/c?\nout/**\nt/a**b\n");
        for path in [
            "abc",
            "src/.o",
            "x/b/c1",
            "d/x/y/bad/bb/c2",
            "out/lib/a",
            "t/axyb",
        ] {
            assert!(rules.ignored(path, false), "{path}");
        }
        for path in [
            "z/abc",
            "a/abc",
            "src/sub/f.o",
            "d/src/f.o",
            "x/b/c12",
            "out",
            "t/a/b",
        ] {
            assert!(!rules.ignored(path, false), "{path}");
        }
    }

    #[test]
    fn comments_escapes_and_trailing_spaces() {
        let mut rules = Rules::default();
        rules.push("", b"\xef\xbb\xbf#comment\r\n\\!bang\n\\#hash\n a   \r\nb\\  \nc\\\\   \n\\*\\?\\[\ninvalid\\");
        for path in ["!bang", "d/#hash", " a", "b ", "c\\", "*?["] {
            assert!(rules.ignored(path, false), "{path}");
        }
        for path in ["#comment", "a", "b", "b  ", "invalid", "invalid\\"] {
            assert!(!rules.ignored(path, false), "{path}");
        }
    }

    #[test]
    fn classes_and_star_retries() {
        let mut rules = Rules::default();
        rules.push(
            "",
            br"*[a-cX][!0-9]*.rs
v[[:digit:]][a-z]
[]\-]x
bad[abc",
        );
        for path in ["abcx.rs", "Xx.rs", "v8z", "]x", "-x"] {
            assert!(rules.ignored(path, false), "{path}");
        }
        for path in ["c1.rs", "vxx", "vx", "bad[abc"] {
            assert!(!rules.ignored(path, false), "{path}");
        }
    }
}
