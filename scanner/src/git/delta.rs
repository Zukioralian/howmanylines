use super::invalid;
use std::io::{Read, Result};

pub(super) const MAX_OBJECT: usize = 512 << 20;

pub(super) fn byte(r: &mut impl Read) -> Result<u8> {
    let mut b = [0];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

// Git sizes are little-endian groups of seven bits, except the first pack
// header byte which also carries the type and leaves just four size bits.
pub(super) fn size(r: &mut impl Read, mut b: u8, mut shift: u32) -> Result<usize> {
    let mut n = (b as u64) & ((1 << shift) - 1);
    while b & 128 != 0 {
        if shift > 29 {
            return Err(invalid("oversized object"));
        }
        b = byte(r)?;
        n |= ((b & 127) as u64) << shift;
        shift += 7;
    }
    if n > MAX_OBJECT as u64 {
        return Err(invalid("object exceeds 512 MiB"));
    }
    Ok(n as usize)
}

pub(super) fn distance(r: &mut impl Read) -> Result<u64> {
    let mut b = byte(r)?;
    let mut n = u64::from(b & 127);
    while b & 128 != 0 {
        b = byte(r)?;
        n = n
            .checked_add(1)
            .and_then(|v| v.checked_mul(128))
            .ok_or_else(|| invalid("bad delta distance"))?
            | u64::from(b & 127);
    }
    Ok(n)
}

pub(super) fn apply(base: &[u8], mut patch: &[u8]) -> Result<Vec<u8>> {
    let b = byte(&mut patch)?;
    if size(&mut patch, b, 7)? != base.len() {
        return Err(invalid("delta base size mismatch"));
    }
    let b = byte(&mut patch)?;
    let target = size(&mut patch, b, 7)?;
    let mut out = Vec::with_capacity(target);
    while !patch.is_empty() {
        let op = byte(&mut patch)?;
        let chunk = match op {
            0 => return Err(invalid("reserved delta opcode")),
            1..128 => {
                let (literal, rest) = patch
                    .split_at_checked(op as usize)
                    .ok_or_else(|| invalid("short delta literal"))?;
                patch = rest;
                literal
            }
            _ => {
                let mut fields = [0; 7];
                for (i, x) in fields.iter_mut().enumerate() {
                    if op & (1 << i) != 0 {
                        *x = byte(&mut patch)?;
                    }
                }
                let offset = u32::from_le_bytes(fields[..4].try_into().unwrap()) as usize;
                let len = u32::from_le_bytes([fields[4], fields[5], fields[6], 0]) as usize;
                let len = if len == 0 { 65536 } else { len };
                base.get(offset..)
                    .and_then(|s| s.get(..len))
                    .ok_or_else(|| invalid("delta copy outside base"))?
            }
        };
        if chunk.len() > target - out.len() {
            return Err(invalid("delta output overflow"));
        }
        out.extend_from_slice(chunk);
    }
    if out.len() != target {
        return Err(invalid("short delta output"));
    }
    Ok(out)
}

#[test]
fn copy_and_insert() {
    assert_eq!(
        apply(b"1234", &[4, 5, 0x91, 1, 2, 3, b'a', b'b', b'c']).unwrap(),
        b"23abc"
    );
    let block = vec![7; 65536];
    assert_eq!(
        apply(&block, &[128, 128, 4, 128, 128, 4, 128]).unwrap(),
        block
    );
    assert_eq!(distance(&mut &[0x80, 0x01][..]).unwrap(), 129);
    for patch in [
        &[4, 1, 0][..],
        &[4, 1, 0x91, 4, 1],
        &[4, 2, 2, 1],
        &[4, 0, 1, 1],
        &[1, 0],
    ] {
        assert!(apply(b"1234", patch).is_err());
    }
}
