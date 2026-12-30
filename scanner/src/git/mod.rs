mod delta;
mod http;
mod pack;
mod sha1;

use crate::{Rules, Stats, lex, snapshot};
use flate2::Decompress;
use pack::Pack;
use std::{
    io::{self, Read, Result},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

type Id = [u8; 20];
fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
fn parse_id(bytes: &[u8]) -> Result<Id> {
    if bytes.len() != 40 {
        return Err(invalid("expected SHA-1 id"));
    }
    let mut id = [0; 20];
    for (dst, pair) in id.iter_mut().zip(bytes.chunks_exact(2)) {
        *dst = str::from_utf8(pair)
            .ok()
            .and_then(|s| u8::from_str_radix(s, 16).ok())
            .ok_or_else(|| invalid("invalid hex id"))?;
    }
    Ok(id)
}

/// Discover HEAD, then fetch exactly this commit only if it has changed.
pub fn scan_if_changed(name: &str, url: &str, previous: Option<&str>) -> Result<Option<String>> {
    let remote = http::Remote::discover(url)?;
    if previous == Some(remote.head()) {
        return Ok(None);
    }
    let pack = Pack::read(remote.pack()?)?;
    let stats = scan_pack(&pack, &parse_id(remote.head().as_bytes())?)?;
    Ok(Some(snapshot(name, Some(remote.head()), &stats)))
}

struct Capped<R> {
    inner: R,
    seen: Arc<AtomicU64>,
    max: u64,
}
impl<R: Read> Read for Capped<R> {
    fn read(&mut self, out: &mut [u8]) -> Result<usize> {
        let n = self.inner.read(out)?;
        let total = self.seen.fetch_add(n as u64, Ordering::Relaxed) + n as u64;
        if total > self.max {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "repository exceeds the size limit",
            ));
        }
        Ok(n)
    }
}

/// One-off scan of an untrusted repository URL for the public checker.
/// `max_bytes` caps the downloaded packfile; inflated objects are capped at
/// four times that, and the whole fetch shares one time budget. Returns the
/// snapshot JSON and the number of pack bytes downloaded.
pub fn scan_repository_limited(
    name: &str,
    url: &str,
    max_bytes: u64,
    budget: Duration,
) -> Result<(String, u64)> {
    let remote = http::Remote::discover_within(url, budget)?;
    let seen = Arc::new(AtomicU64::new(0));
    let capped = Capped {
        inner: remote.pack()?,
        seen: seen.clone(),
        max: max_bytes,
    };
    let pack = Pack::read_limited(capped, max_bytes.saturating_mul(4))?;
    let stats = scan_pack(&pack, &parse_id(remote.head().as_bytes())?)?;
    Ok((
        snapshot(name, Some(remote.head()), &stats),
        seen.load(Ordering::Relaxed),
    ))
}

struct File {
    name: Box<str>,
    id: Id,
}
struct Walk<'a> {
    pack: &'a Pack,
    rules: Rules,
    decoder: Decompress,
    files: Vec<File>,
}

fn entry(input: &mut &[u8]) -> Result<(&'static str, String, Id)> {
    let end = input
        .iter()
        .position(|&x| x == 0)
        .ok_or_else(|| invalid("unterminated tree entry"))?;
    let (meta, tail) = input.split_at(end);
    let space = meta
        .iter()
        .position(|&x| x == b' ')
        .ok_or_else(|| invalid("missing tree mode"))?;
    let mode = match &meta[..space] {
        b"40000" => "dir",
        b"100644" | b"100755" => "file",
        b"120000" | b"160000" => "link",
        _ => return Err(invalid("unknown tree mode")),
    };
    let name = String::from_utf8_lossy(&meta[space + 1..]).into_owned();
    if name.contains('/') || matches!(name.as_str(), "" | "." | "..") {
        return Err(invalid("invalid tree name"));
    }
    let (id, rest) = tail[1..]
        .split_at_checked(20)
        .ok_or_else(|| invalid("truncated tree id"))?;
    *input = rest;
    Ok((mode, name, id.try_into().unwrap()))
}

impl Walk<'_> {
    fn visit(&mut self, id: &Id, path: &mut String, depth: usize) -> Result<()> {
        if depth > 256 {
            return Err(invalid("excessive tree depth"));
        }
        let data = self.pack.get(id, 2, &mut self.decoder)?;
        let mut tree = data.as_ref();
        let mut entries = Vec::new();
        let mut scoped = false;
        while !tree.is_empty() {
            let (mode, name, id) = entry(&mut tree)?;
            if mode == "link" || name == ".git" {
                continue;
            }
            if mode == "file" && name == ".gitignore" {
                if scoped {
                    return Err(invalid("duplicate .gitignore"));
                }
                self.rules
                    .push(path, &self.pack.get(&id, 3, &mut self.decoder)?);
                scoped = true;
            } else if mode == "dir" || lex::candidate(&name) {
                entries.push((mode, name, id));
            }
        }
        let prefix = path.len();
        for (mode, name, id) in entries {
            if prefix > 0 {
                path.push('/');
            }
            path.push_str(&name);
            if !self.rules.ignored(path, mode == "dir") {
                if mode == "dir" {
                    self.visit(&id, path, depth + 1)?;
                } else {
                    self.files.push(File {
                        name: name.into_boxed_str(),
                        id,
                    });
                }
            }
            path.truncate(prefix);
        }
        if scoped {
            self.rules.pop();
        }
        Ok(())
    }
}

fn scan_pack(pack: &Pack, head: &Id) -> Result<Stats> {
    let mut walk = Walk {
        pack,
        rules: Rules::default(),
        decoder: Decompress::new(true),
        files: Vec::new(),
    };
    let commit = pack.get(head, 1, &mut walk.decoder)?;
    let tree = commit
        .split(|&b| b == b'\n')
        .next()
        .and_then(|s| s.strip_prefix(b"tree "))
        .ok_or_else(|| invalid("commit lacks root tree"))?;
    walk.visit(&parse_id(tree)?, &mut String::new(), 0)?;
    let files = walk.files;
    // Each worker owns one inflater and a tiny language map. No blob crosses a
    // channel, and repeated blobs are classified per name (not per object id).
    let count = |chunk: &[File]| -> Result<Stats> {
        let mut decoder = Decompress::new(true);
        let mut stats = Stats::default();
        for file in chunk {
            stats.record(&file.name, &pack.get(&file.id, 3, &mut decoder)?);
        }
        Ok(stats)
    };
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8)
        .min(files.len().div_ceil(128));
    if workers < 2 {
        return count(&files);
    }
    thread::scope(|scope| {
        let mut chunks = files.chunks(files.len().div_ceil(workers));
        let first = chunks.next().unwrap();
        let jobs: Vec<_> = chunks
            .map(|chunk| scope.spawn(move || count(chunk)))
            .collect();
        let mut stats = count(first)?;
        for job in jobs {
            let partial = job.join().unwrap()?;
            stats.total += partial.total;
            stats.code_total += partial.code_total;
            stats.data_total += partial.data_total;
            for (lang, n) in partial.languages {
                *stats.languages.entry(lang).or_default() += n;
            }
        }
        Ok(stats)
    })
}

#[cfg(test)]
mod tests;
