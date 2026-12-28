//! SHA-1 for Git's canonical object names and the pack trailer. Not authentication.
use super::Id;

pub(super) struct Sha1 {
    state: [u32; 5],
    buffer: [u8; 64],
    len: u64,
}

impl Sha1 {
    pub fn new() -> Self {
        Self {
            state: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0],
            buffer: [0; 64],
            len: 0,
        }
    }

    pub fn update(&mut self, mut bytes: &[u8]) {
        let used = self.len as usize % 64;
        self.len += bytes.len() as u64;
        if used != 0 {
            let n = (64 - used).min(bytes.len());
            self.buffer[used..used + n].copy_from_slice(&bytes[..n]);
            if used + n < 64 {
                return;
            }
            compress(&mut self.state, &self.buffer);
            bytes = &bytes[n..];
        }
        let (blocks, rest) = bytes.as_chunks::<64>();
        for block in blocks {
            compress(&mut self.state, block);
        }
        self.buffer[..rest.len()].copy_from_slice(rest);
    }

    pub fn finish(mut self) -> Id {
        let bits = self.len.wrapping_mul(8);
        let mut pad = [0; 64];
        pad[0] = 128;
        self.update(&pad[..64 - ((self.len as usize + 8) % 64)]);
        self.update(&bits.to_be_bytes());
        let mut id = [0; 20];
        for (dst, word) in id.chunks_exact_mut(4).zip(self.state) {
            dst.copy_from_slice(&word.to_be_bytes());
        }
        id
    }
}

fn compress(state: &mut [u32; 5], block: &[u8; 64]) {
    let mut words = [0u32; 80];
    for (word, bytes) in words.iter_mut().zip(block.as_chunks::<4>().0) {
        *word = u32::from_be_bytes(*bytes);
    }
    for i in 16..80 {
        words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = *state;
    for (i, w) in words.into_iter().enumerate() {
        let (f, k) = match i {
            0..20 => ((b & c) | (!b & d), 0x5a827999),
            20..40 => (b ^ c ^ d, 0x6ed9eba1),
            40..60 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
            _ => (b ^ c ^ d, 0xca62c1d6),
        };
        let t = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(w);
        [a, b, c, d, e] = [t, a, b.rotate_left(30), c, d];
    }
    for (dst, value) in state.iter_mut().zip([a, b, c, d, e]) {
        *dst = dst.wrapping_add(value);
    }
}

#[test]
fn fragmented_hash() {
    let mut hash = Sha1::new();
    for _ in 0..1000 {
        hash.update(&[b'a'; 1000]);
    }
    assert_eq!(
        hash.finish(),
        super::parse_id(b"34aa973cd4c4daa4f61eeb2bdbad27316534016f").unwrap()
    );
}
