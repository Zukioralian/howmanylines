//! Public repository checker, suggestions and the admin review queue.
//!
//! Suggestions live in one JSON file on the server (HOWMANYLINES_SUGGESTIONS, by
//! default `suggestions.json` inside the data directory). The admin password
//! comes only from the HOWMANYLINES_ADMIN_PASSWORD environment variable; without it
//! the admin endpoints stay disabled.

use howmanylines::catalog::Program;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::{self, Write},
    net::{IpAddr, ToSocketAddrs},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_REPO_BYTES: u64 = 500 * 1024 * 1024;
pub const SCAN_BUDGET_SECS: u64 = 180;

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// Canonical form used for duplicate detection and caching, plus the URL we
/// actually fetch. Accepts https links and `git@host:path` SSH forms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoUrl {
    pub key: String,
    pub fetch: String,
    pub name: String,
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.octets()[0] == 0
                || (v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]))
                || (v4.octets()[0] == 192 && v4.octets()[1] == 0)
                || v4.octets()[0] >= 240)
        }
        IpAddr::V6(v6) => {
            !(v6.is_loopback()
                || v6.is_multicast()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80)
        }
    }
}

pub fn parse_repo_url(input: &str) -> Result<RepoUrl, &'static str> {
    let input = input.trim();
    if input.is_empty() || input.len() > 512 || input.contains(char::is_whitespace) {
        return Err("Нужна одна ссылка на репозиторий");
    }
    // git@github.com:owner/repo.git -> https://github.com/owner/repo.git
    let owned;
    let input = if let Some(rest) = input.strip_prefix("git@") {
        let (host, path) = rest.split_once(':').ok_or("Непонятная ссылка")?;
        owned = format!("https://{host}/{path}");
        &owned
    } else if let Some(rest) = input.strip_prefix("ssh://git@") {
        owned = format!("https://{rest}");
        &owned
    } else {
        input
    };
    let rest = input
        .strip_prefix("https://")
        .ok_or("Ссылка должна начинаться с https://")?;
    if rest.contains(['?', '#', '\\', '"', '<', '>', '@']) {
        return Err("В ссылке есть лишние символы");
    }
    let (authority, path) = rest
        .split_once('/')
        .ok_or("В ссылке нет пути репозитория")?;
    let host = match authority.split_once(':') {
        Some((host, "443")) => host,
        Some(_) => return Err("Нестандартный порт не поддерживается"),
        None => authority,
    }
    .to_ascii_lowercase();
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".lan")
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_[]:".contains(&b))
    {
        return Err("Непонятный хост в ссылке");
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>()
        && !public_ip(ip)
    {
        return Err("Локальные и частные адреса не проверяем");
    }
    let path = path.trim_matches('/');
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() < 2
        || segments
            .iter()
            .any(|s| s.is_empty() || matches!(*s, "." | ".."))
    {
        return Err("Нужна ссылка вида https://хост/владелец/репозиторий");
    }
    let mut clean = path.to_string();
    if clean.to_ascii_lowercase().ends_with(".git") {
        clean.truncate(clean.len() - 4);
        clean = clean.trim_end_matches('/').to_string();
    }
    if clean.is_empty() {
        return Err("В ссылке нет пути репозитория");
    }
    let name = clean.rsplit('/').next().unwrap_or("repository").to_string();
    Ok(RepoUrl {
        key: format!("{host}/{}", clean.to_ascii_lowercase()),
        fetch: format!("https://{host}/{clean}"),
        name,
    })
}

/// Reject hosts that resolve to non-public addresses (SSRF guard). The fetch
/// resolves again, so this is a filter, not a pin; redirects stay inside the
/// git smart-HTTP discovery the scanner already validates.
pub fn check_public_host(url: &RepoUrl) -> Result<(), &'static str> {
    let host = url.key.split('/').next().unwrap_or_default();
    if host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
        return Ok(()); // literal addresses were checked in parse_repo_url
    }
    let mut resolved = (host, 443)
        .to_socket_addrs()
        .map_err(|_| "Хост не разрешается в DNS")?;
    let mut any = false;
    for addr in &mut resolved {
        any = true;
        if !public_ip(addr.ip()) {
            return Err("Хост указывает на локальный или частный адрес");
        }
    }
    if any {
        Ok(())
    } else {
        Err("Хост не разрешается в DNS")
    }
}

pub fn find_duplicate<'a>(programs: &'a [Program], url: &RepoUrl) -> Option<&'a Program> {
    programs.iter().find(|p| {
        [Some(&p.url), p.mirror.as_ref()]
            .into_iter()
            .flatten()
            .any(|known| parse_repo_url(known).is_ok_and(|known| known.key == url.key))
    })
}

#[derive(Clone, Debug)]
pub struct Suggestion {
    pub id: String,
    pub url: String,
    pub name: String,
    pub category: String,
    pub comment: String,
    pub status: String, // pending | approved | rejected
    pub created: u64,
}

impl Suggestion {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id, "url": self.url, "name": self.name,
            "category": self.category, "comment": self.comment,
            "status": self.status, "created": self.created,
        })
    }
    fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            id: v["id"].as_str()?.into(),
            url: v["url"].as_str()?.into(),
            name: v["name"].as_str().unwrap_or_default().into(),
            category: v["category"].as_str().unwrap_or_default().into(),
            comment: v["comment"].as_str().unwrap_or_default().into(),
            status: v["status"].as_str().unwrap_or("pending").into(),
            created: v["created"].as_u64().unwrap_or(0),
        })
    }
}

pub struct Suggestions {
    path: PathBuf,
    pub items: Vec<Suggestion>,
}

impl Suggestions {
    pub fn load(path: PathBuf) -> io::Result<Self> {
        let items = match fs::read(&path) {
            Ok(bytes) => {
                let value: Value = serde_json::from_slice(&bytes)?;
                value
                    .as_array()
                    .map(|rows| rows.iter().filter_map(Suggestion::from_json).collect())
                    .unwrap_or_default()
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        Ok(Self { path, items })
    }

    pub fn save(&self) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let rows: Vec<Value> = self.items.iter().map(Suggestion::to_json).collect();
        let temp = self.path.with_extension("json.partial");
        let mut file = fs::File::create(&temp)?;
        file.write_all(serde_json::to_vec_pretty(&rows)?.as_slice())?;
        file.sync_all()?;
        fs::rename(&temp, &self.path)?;
        if let Some(parent) = self.path.parent() {
            fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    }

    pub fn list_json(&self) -> Value {
        Value::Array(self.items.iter().rev().map(Suggestion::to_json).collect())
    }
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    if let Ok(mut file) = fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = file.read_exact(&mut buf);
    } else {
        // Fallback only if urandom is unavailable; mixes time and pid.
        let mut seed = now() ^ (std::process::id() as u64) << 32;
        for byte in &mut buf {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            *byte = (seed >> 33) as u8;
        }
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn password_matches(given: &str, expected: &str) -> bool {
    let (a, b) = (given.as_bytes(), expected.as_bytes());
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        diff |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0);
    }
    diff == 0 && !expected.is_empty()
}

pub struct Sessions {
    tokens: HashSet<String>,
}

impl Sessions {
    pub fn new() -> Self {
        Self {
            tokens: HashSet::new(),
        }
    }
    pub fn create(&mut self) -> String {
        if self.tokens.len() >= 64 {
            self.tokens.clear();
        }
        let token = random_hex(32);
        self.tokens.insert(token.clone());
        token
    }
    pub fn valid(&self, cookie_header: Option<&str>) -> bool {
        let Some(header) = cookie_header else {
            return false;
        };
        header.split(';').any(|part| {
            part.trim()
                .strip_prefix("howmanylines_admin=")
                .is_some_and(|token| self.tokens.contains(token))
        })
    }
    pub fn drop_token(&mut self, cookie_header: Option<&str>) {
        if let Some(header) = cookie_header {
            for part in header.split(';') {
                if let Some(token) = part.trim().strip_prefix("howmanylines_admin=") {
                    self.tokens.remove(token);
                }
            }
        }
    }
}

fn toml_string(value: &str) -> Option<String> {
    if value.is_empty()
        || value.trim() != value
        || value
            .chars()
            .any(|c| c.is_control() || c == '"' || c == '\\')
        || value.len() > 120
    {
        return None;
    }
    Some(format!("\"{value}\""))
}

/// Append an approved program to programs.toml. The catalog parser stays the
/// authority: the caller re-parses the whole file before committing to it.
pub fn append_program(
    config: &Path,
    name: &str,
    category: &str,
    url: &str,
    update: &str,
) -> io::Result<Program> {
    if name.starts_with('.')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ._+-".contains(&b))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Имя проекта: латинские буквы, цифры, пробел и . _ + -",
        ));
    }
    if !matches!(update, "commit" | "daily" | "weekly") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "update должен быть commit, daily или weekly",
        ));
    }
    let entry = format!(
        "\n[[program]]\nname = {}\ncategory = {}\nurl = {}\nupdate = {}\n",
        toml_string(name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Плохое имя"))?,
        toml_string(category)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Плохая категория"))?,
        toml_string(url)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Плохой URL"))?,
        toml_string(update).unwrap(),
    );
    let mut text = fs::read_to_string(config)?;
    text.push_str(&entry);
    // Validate the whole catalog before writing anything.
    let programs = howmanylines::catalog::parse(&text)?;
    let program = programs
        .into_iter()
        .find(|p| p.name == name)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Каталог не принял запись"))?;
    let temp = config.with_extension("toml.partial");
    let mut file = fs::File::create(&temp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    fs::rename(&temp, config)?;
    Ok(program)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(name: &str, url: &str) -> Program {
        Program {
            name: name.into(),
            category: "Fetch".into(),
            url: url.into(),
            update: "commit".into(),
            archived: false,
            mirror: None,
        }
    }

    #[test]
    fn normalizes_links_and_finds_duplicates() {
        let a = parse_repo_url("https://github.com/Zukioralian/omni-fetch.git").unwrap();
        for same in [
            "https://github.com/zukioralian/omni-fetch",
            "https://GitHub.com/Zukioralian/omni-fetch/",
            "git@github.com:Zukioralian/omni-fetch.git",
            "ssh://git@github.com/Zukioralian/omni-fetch.git",
        ] {
            assert_eq!(parse_repo_url(same).unwrap().key, a.key, "{same}");
        }
        assert_eq!(a.name, "omni-fetch");
        let programs = [program(
            "omni-fetch",
            "https://github.com/Zukioralian/omni-fetch.git",
        )];
        assert!(find_duplicate(&programs, &a).is_some());
        let other = parse_repo_url("https://github.com/fastfetch-cli/fastfetch").unwrap();
        assert!(find_duplicate(&programs, &other).is_none());
    }

    #[test]
    fn rejects_unsafe_links() {
        for bad in [
            "http://github.com/a/b",
            "https://localhost/a/b",
            "https://127.0.0.1/a/b",
            "https://10.0.0.5/a/b",
            "https://[::1]/a/b",
            "https://user@github.com/a/b",
            "https://github.com:8443/a/b",
            "https://github.com/only-owner",
            "https://github.com/a/../b",
            "file:///etc/passwd",
            "https://github.com/a/b?x=1",
        ] {
            assert!(parse_repo_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn suggestions_roundtrip_and_approve_appends_catalog() {
        let dir = std::env::temp_dir().join(format!("howmanylines-submit-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut store = Suggestions::load(dir.join("suggestions.json")).unwrap();
        store.items.push(Suggestion {
            id: "1".into(),
            url: "https://github.com/a/b".into(),
            name: "b".into(),
            category: "Fetch".into(),
            comment: String::new(),
            status: "pending".into(),
            created: 1,
        });
        store.save().unwrap();
        let loaded = Suggestions::load(dir.join("suggestions.json")).unwrap();
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].url, "https://github.com/a/b");

        let config = dir.join("programs.toml");
        fs::write(
            &config,
            "[[program]]\nname = \"a\"\ncategory = \"Fetch\"\nurl = \"https://example.org/a.git\"\nupdate = \"commit\"\n",
        )
        .unwrap();
        let added = append_program(
            &config,
            "b",
            "Fetch",
            "https://github.com/a/b.git",
            "commit",
        )
        .unwrap();
        assert_eq!(added.name, "b");
        assert_eq!(
            howmanylines::catalog::parse(&fs::read_to_string(&config).unwrap())
                .unwrap()
                .len(),
            2
        );
        assert!(
            append_program(&config, "bad/name", "Fetch", "https://x.org/a/b", "commit").is_err()
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn password_and_sessions() {
        assert!(password_matches("secret", "secret"));
        assert!(!password_matches("secret", "secre"));
        assert!(!password_matches("", ""));
        let mut sessions = Sessions::new();
        let token = sessions.create();
        let cookie = format!("other=1; howmanylines_admin={token}");
        assert!(sessions.valid(Some(&cookie)));
        assert!(!sessions.valid(Some("howmanylines_admin=nope")));
        sessions.drop_token(Some(&cookie));
        assert!(!sessions.valid(Some(&cookie)));
    }
}
