use super::{Id, delta, invalid, sha1::Sha1};
use flate2::{Decompress, FlushDecompress, Status};
use std::{
    borrow::Cow,
    collections::HashMap,
    io::{BufRead, BufReader, Read, Result},
};

// Only cache decoded bytes for small snapshots. Keep larger entries in their
// original wire representation, including delta instructions, not a checkout.
const CACHE: usize = 32 << 20;
const MAX_CHAIN: usize = 128;
const TYPES: [&str; 5] = ["", "commit", "tree", "blob", "tag"];

pub(super) fn oid(kind: u8, data: &[u8]) -> Id {
    use std::io::Write;
    let mut buf = [0; 32];
    let mut rest = &mut buf[..];
    write!(rest, "{} {}\0", TYPES[kind as usize], data.len()).unwrap();
    let n = 32 - rest.len();
    let mut hash = Sha1::new();
    hash.update(&buf[..n]);
    hash.update(data);
    hash.finish()
}

struct Wire<R> {
    input: BufReader<R>,
    hash: Sha1,
    pos: u64,
}
impl<R: Read> Read for Wire<R> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let n = self.input.read(buf)?;
        self.hash.update(&buf[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: Read> Wire<R> {
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut a = [0; N];
        self.read_exact(&mut a)?;
        Ok(a)
    }

    fn inflate(
        &mut self,
        decoder: &mut Decompress,
        size: usize,
        save: bool,
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        let mut raw = Vec::with_capacity(size + 1);
        let mut compressed = Vec::new();
        decoder.reset(true);
        loop {
            let input = self.input.fill_buf()?;
            let before = decoder.total_in();
            let status = decoder.decompress_vec(input, &mut raw, FlushDecompress::None)?;
            let n = (decoder.total_in() - before) as usize;
            self.hash.update(&input[..n]);
            if save {
                compressed.extend_from_slice(&input[..n]);
            }
            self.input.consume(n);
            self.pos += n as u64;
            if status == Status::StreamEnd && raw.len() == size {
                return Ok((raw, compressed));
            }
            if n == 0 || raw.len() > size || status == Status::StreamEnd {
                return Err(invalid("bad pack zlib stream or size"));
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Base {
    Plain(u8),
    Offset(usize),
    Ref(Id),
}
struct Entry {
    base: Base,
    kind: u8,
    size: usize,
    compressed: bool,
    bytes: Box<[u8]>,
}

impl Entry {
    fn decode<'a>(&'a self, decoder: &mut Decompress) -> Result<Cow<'a, [u8]>> {
        if !self.compressed {
            return Ok(Cow::Borrowed(&self.bytes));
        }
        decoder.reset(true);
        let mut out = Vec::with_capacity(self.size + 1);
        if decoder.decompress_vec(&self.bytes, &mut out, FlushDecompress::Finish)?
            != Status::StreamEnd
            || out.len() != self.size
        {
            return Err(invalid("corrupt compressed entry"));
        }
        Ok(Cow::Owned(out))
    }
}

#[derive(Default)]
pub(super) struct Pack {
    ids: HashMap<Id, usize>,
    entries: Vec<Entry>,
}

impl Pack {
    pub fn read(input: impl Read) -> Result<Self> {
        Self::unpack(input, CACHE)
    }

    /// Like `read`, but reject a snapshot whose objects declare more than
    /// `max_total` inflated bytes in total (zip-bomb guard for public scans).
    pub fn read_limited(input: impl Read, max_total: u64) -> Result<Self> {
        Self::unpack_limited(input, CACHE, max_total)
    }

    pub(super) fn unpack(input: impl Read, budget: usize) -> Result<Self> {
        Self::unpack_limited(input, budget, u64::MAX)
    }

    fn unpack_limited(input: impl Read, mut budget: usize, max_total: u64) -> Result<Self> {
        let mut wire = Wire {
            input: BufReader::with_capacity(65536, input),
            hash: Sha1::new(),
            pos: 0,
        };
        if wire.array::<4>()? != *b"PACK" || !matches!(u32::from_be_bytes(wire.array()?), 2 | 3) {
            return Err(invalid("bad pack header"));
        }
        let count = u32::from_be_bytes(wire.array()?);
        let mut offsets = HashMap::new();
        let mut pack = Pack::default();
        let mut decoder = Decompress::new(true);
        let mut pending = Vec::new();
        let mut declared_total: u64 = 0;
        for i in 0..count as usize {
            let offset = wire.pos;
            let b = delta::byte(&mut wire)?;
            let size = delta::size(&mut wire, b, 4)?;
            let base = match (b >> 4) & 7 {
                kind @ 1..=4 => Base::Plain(kind),
                6 => {
                    let pos = offset
                        .checked_sub(delta::distance(&mut wire)?)
                        .ok_or_else(|| invalid("invalid OFS_DELTA"))?;
                    Base::Offset(
                        *offsets
                            .get(&pos)
                            .ok_or_else(|| invalid("missing delta offset"))?,
                    )
                }
                7 => Base::Ref(wire.array()?),
                _ => return Err(invalid("invalid pack type")),
            };
            declared_total = declared_total
                .checked_add(size as u64)
                .filter(|total| *total <= max_total)
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::FileTooLarge,
                        "repository snapshot is too large",
                    )
                })?;
            offsets.insert(offset, i);
            let compressed = size > budget;
            let (raw, z) = wire.inflate(&mut decoder, size, compressed)?;
            let kind = if let Base::Plain(kind) = base {
                pack.ids.insert(oid(kind, &raw), i);
                kind
            } else {
                pending.push(i);
                0
            };
            let bytes = if compressed {
                z
            } else {
                budget -= size;
                raw
            };
            pack.entries.push(Entry {
                kind,
                base,
                size,
                compressed,
                bytes: bytes.into_boxed_slice(),
            });
        }
        drop(offsets);
        let mut trailer = [0; 20];
        wire.input.read_exact(&mut trailer)?;
        if wire.hash.finish() != trailer || !wire.input.fill_buf()?.is_empty() {
            return Err(invalid("invalid pack trailer"));
        }
        // REF_DELTA may point forward. Resolve after indexing all plain objects,
        // recording offsets so subsequent reads need no hash lookups per hop.
        for _ in 0..MAX_CHAIN {
            if pending.is_empty() {
                break;
            }
            let mut unresolved = 0;
            for n in 0..pending.len() {
                let i = pending[n];
                let base = match pack.entries[i].base {
                    Base::Offset(j) => Some(j),
                    Base::Ref(id) => pack.ids.get(&id).copied(),
                    Base::Plain(_) => unreachable!(),
                };
                let Some(j) = base.filter(|&j| pack.entries[j].kind != 0) else {
                    pending[unresolved] = i;
                    unresolved += 1;
                    continue;
                };
                let kind = pack.entries[j].kind;
                pack.entries[i].base = Base::Offset(j);
                pack.entries[i].kind = kind;
                let data = pack.materialize(i, &mut decoder)?;
                let id = oid(kind, &data);
                if data.len() <= budget {
                    budget -= data.len();
                    pack.entries[i] = Entry {
                        kind,
                        base: Base::Plain(kind),
                        size: data.len(),
                        compressed: false,
                        bytes: data.into_owned().into_boxed_slice(),
                    };
                }
                pack.ids.insert(id, i);
            }
            if unresolved == pending.len() {
                break;
            }
            pending.truncate(unresolved);
        }
        if !pending.is_empty() {
            return Err(invalid("missing or cyclic delta base"));
        }
        Ok(pack)
    }

    fn materialize<'a>(&'a self, mut i: usize, decoder: &mut Decompress) -> Result<Cow<'a, [u8]>> {
        let mut chain = [0; MAX_CHAIN];
        let mut len = 0;
        while let Base::Offset(parent) = self.entries[i].base {
            if len == MAX_CHAIN {
                return Err(invalid("excessive delta depth"));
            }
            chain[len] = i;
            len += 1;
            i = parent;
        }
        let mut data = self.entries[i].decode(decoder)?;
        for &child in chain[..len].iter().rev() {
            let patch = self.entries[child].decode(decoder)?;
            data = Cow::Owned(delta::apply(&data, &patch)?);
        }
        Ok(data)
    }

    pub fn get<'a>(
        &'a self,
        id: &Id,
        expected: u8,
        decoder: &mut Decompress,
    ) -> Result<Cow<'a, [u8]>> {
        let &i = self
            .ids
            .get(id)
            .ok_or_else(|| invalid("tree refers to missing object"))?;
        if self.entries[i].kind != expected {
            return Err(invalid("unexpected Git object type"));
        }
        self.materialize(i, decoder)
    }
}
