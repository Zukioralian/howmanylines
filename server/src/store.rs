use axum::body::Bytes;
use howmanylines::catalog::Program;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    path::Path,
};

pub struct Project {
    pub category: String,
    pub head: Option<String>,
    pub detail: Bytes,
    pub history: Bytes,
    pub badge: Option<Bytes>,
}

pub struct Catalog {
    pub projects: HashMap<String, Project>,
    pub list: Bytes,
    pub comparisons: HashMap<(String, String), Bytes>,
}

fn encode(v: &Value) -> Bytes {
    serde_json::to_vec(v).unwrap().into()
}

fn badge(name: &str, code: u64) -> Bytes {
    // Catalog names are restricted to ASCII letters, digits, spaces and ._+-.
    let label = format!("{name}:");
    let value = format!("{code} lines");
    let l = label.len() * 7 + 12;
    let r = value.len() * 7 + 12;
    let w = l + r;
    let x = l / 2;
    let y = l + r / 2;
    format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="20" role="img" aria-label="{label} {value}"><title>{label} {value}</title><linearGradient id="g" x2="0" y2="100%"><stop stop-color="#fff" stop-opacity=".14"/><stop offset="1" stop-opacity=".09"/></linearGradient><clipPath id="c"><rect width="{w}" height="20" rx="3"/></clipPath><g clip-path="url(#c)"><rect width="{l}" height="20" fill="#555"/><rect x="{l}" width="{r}" height="20" fill="#0877b5"/><rect width="{w}" height="20" fill="url(#g)"/></g><g fill="white" font-family="DejaVu Sans Mono,monospace" font-size="11" text-anchor="middle"><text x="{x}" y="14">{label}</text><text x="{y}" y="14">{value}</text></g></svg>"##).into()
}

fn metadata(p: &Program) -> Value {
    json!({"project":p.name,"category":p.category,"url":p.url,"mirror":p.mirror,"archived":p.archived,"update":p.update})
}

/// Code lines without data/config. Snapshots from before the split have no
/// `code_total`; recompute it from the language breakdown instead.
fn code_lines(v: &Value) -> u64 {
    if let Some(n) = v["code_total"]["code"].as_u64() {
        return n;
    }
    match v["languages"].as_object() {
        Some(languages) => languages
            .iter()
            .filter(|(name, _)| !howmanylines::is_data_language(name))
            .filter_map(|(_, n)| n["code"].as_u64())
            .sum(),
        None => v["total"]["code"].as_u64().unwrap_or(0),
    }
}

fn point(v: &Value) -> Value {
    json!({"date":v["date"],"commit":v["commit"],"code":code_lines(v)})
}

fn decode(p: &Program, data: &[u8]) -> io::Result<Value> {
    let v: Value = serde_json::from_slice(data)?;
    if v["project"] != p.name
        || !v["commit"]
            .as_str()
            .is_some_and(|h| h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        || !v["date"].is_u64()
        || !v["languages"].is_object()
        || !["code", "files", "comments", "blank"]
            .iter()
            .all(|k| v["total"][*k].is_u64())
        || !["code_total", "data_total"].iter().all(|field| {
            v[*field].is_null()
                || ["code", "files", "comments", "blank"]
                    .iter()
                    .all(|k| v[*field][*k].is_u64())
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid snapshot for {}", p.name),
        ));
    }
    Ok(v)
}

impl Project {
    fn new(p: &Program, latest: Option<Value>, history: Bytes) -> Self {
        let mut detail = metadata(p);
        let mut head = None;
        let mut image = None;
        if let Some(snapshot) = latest {
            head = snapshot["commit"].as_str().map(str::to_owned);
            image = Some(badge(&p.name, code_lines(&snapshot)));
            detail
                .as_object_mut()
                .unwrap()
                .extend(snapshot.as_object().unwrap().clone());
        }
        Self {
            category: p.category.clone(),
            head,
            detail: encode(&detail),
            history,
            badge: image,
        }
    }

    pub fn load(root: &Path, p: &Program) -> io::Result<Self> {
        let dir = root.join(&p.name);
        fs::create_dir_all(&dir)?;
        let mut files = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let file = entry?.path();
            if file.extension().is_some_and(|s| s == "json") {
                files.push(file);
            }
        }
        files.sort_unstable();
        let mut latest = None;
        let mut history = Vec::new();
        for file in files {
            let v = decode(p, &fs::read(file)?)?;
            history.push(point(&v));
            latest = Some(v);
        }
        Ok(Self::new(p, latest, serde_json::to_vec(&history)?.into()))
    }

    // The writer never holds the HTTP lock across disk I/O. Publish a fully
    // synced inode without replacing an existing snapshot, even on collision.
    pub fn save(root: &Path, p: &Program, json: &str, history: &Bytes) -> io::Result<Self> {
        let v = decode(p, json.as_bytes())?;
        let dir = root.join(&p.name);
        let name = format!(
            "{:020}-{}",
            v["date"].as_u64().unwrap(),
            v["commit"].as_str().unwrap()
        );
        let temp = dir.join(format!(".{name}.partial"));
        let mut file = fs::File::create(&temp)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        fs::hard_link(&temp, dir.join(format!("{name}.json")))?;
        fs::remove_file(temp)?;
        fs::File::open(&dir)?.sync_all()?;
        let mut next = Vec::with_capacity(history.len() + 100);
        next.extend_from_slice(&history[..history.len() - 1]);
        if history.len() > 2 {
            next.push(b',');
        }
        serde_json::to_writer(&mut next, &point(&v))?;
        next.push(b']');
        Ok(Self::new(p, Some(v), next.into()))
    }
}

impl Catalog {
    pub fn load(root: &Path, programs: &[Program]) -> io::Result<Self> {
        let mut catalog = Self {
            projects: HashMap::new(),
            list: Bytes::new(),
            comparisons: HashMap::new(),
        };
        for p in programs {
            catalog
                .projects
                .insert(p.name.clone(), Project::load(root, p)?);
        }
        catalog.refresh(programs);
        Ok(catalog)
    }

    pub fn refresh(&mut self, programs: &[Program]) {
        let mut list = vec![b'['];
        for p in programs {
            if list.len() > 1 {
                list.push(b',');
            }
            list.extend_from_slice(&self.projects[&p.name].detail);
        }
        list.push(b']');
        self.list = list.into();
        self.comparisons.clear();
    }
}

#[test]
fn snapshots_survive_restart_without_overwrite() -> io::Result<()> {
    use howmanylines::{Stats, snapshot};
    let root = std::env::temp_dir().join(format!("howmanylines-store-{}", std::process::id()));
    let p = Program {
        name: "Demo".into(),
        url: "https://example.org/demo".into(),
        category: "Test".into(),
        update: "commit".into(),
        archived: false,
        mirror: None,
    };
    let mut state = Project::load(&root, &p)?;
    for n in [1, 2] {
        let mut stats = Stats::default();
        stats.code_total.code = n;
        stats.data_total.code = 100;
        stats.total.code = n + 100;
        let mut v: Value =
            serde_json::from_str(&snapshot(&p.name, Some(&format!("{n:040x}")), &stats))?;
        v["date"] = json!(n);
        let data = v.to_string();
        state = Project::save(&root, &p, &data, &state.history)?;
        assert!(Project::save(&root, &p, &data, &state.history).is_err());
    }
    let saved = Project::load(&root, &p)?;
    fs::remove_dir_all(root)?;
    assert_eq!(saved.history, state.history);
    let history: Value = serde_json::from_slice(&saved.history)?;
    assert_eq!(history[0]["code"], 1);
    assert_eq!(history[1]["code"], 2);
    assert!(
        str::from_utf8(&saved.badge.unwrap())
            .unwrap()
            .contains("Demo: 2 lines")
    );
    Ok(())
}
