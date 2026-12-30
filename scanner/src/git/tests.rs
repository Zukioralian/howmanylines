use super::*;
use flate2::{Compression, write::ZlibEncoder};
use std::io::Write;

fn object(wire: &mut Vec<u8>, kind: u8, base: &[u8], data: &[u8]) {
    let mut n = data.len();
    let mut b = kind * 16 + (n & 15) as u8;
    n >>= 4;
    while n != 0 {
        wire.push(b | 128);
        b = (n & 127) as u8;
        n >>= 7;
    }
    wire.push(b);
    wire.extend_from_slice(base);
    let mut z = ZlibEncoder::new(wire, Compression::fast());
    z.write_all(data).unwrap();
    z.finish().unwrap();
}

#[test]
fn shallow_tree_forward_ref_ofs_ignore_and_corruption() {
    let mut wire = b"PACK\0\0\0\x02\0\0\0\x06".to_vec();
    let base = b"fn f() {}\n";
    let result = b"fn f() {}\n//\n";
    let patch = [10, 13, 0x90, 10, 3, b'/', b'/', b'\n'];
    let first = wire.len();
    object(&mut wire, 7, &pack::oid(3, base), &patch);
    let dist = (wire.len() - first) as u8;
    object(&mut wire, 6, &[dist], &[13, 14, 0x90, 13, 1, b'\n']);
    object(&mut wire, 3, &[], base);
    let ignore = b"ignored.rs\n";
    object(&mut wire, 3, &[], ignore);
    let mut tree = Vec::new();
    for (name, data) in [
        (".gitignore", ignore.as_slice()),
        ("a.rs", result),
        ("b.rs", b"fn f() {}\n//\n\n"),
        ("ignored.rs", base),
    ] {
        write!(tree, "100644 {name}\0").unwrap();
        tree.extend_from_slice(&pack::oid(3, data));
    }
    object(&mut wire, 2, &[], &tree);
    let mut commit = String::from("tree ");
    for b in pack::oid(2, &tree) {
        use std::fmt::Write;
        write!(commit, "{b:02x}").unwrap();
    }
    commit.push_str("\n\ntest\n");
    object(&mut wire, 1, &[], commit.as_bytes());
    let mut hash = sha1::Sha1::new();
    hash.update(&wire);
    wire.extend_from_slice(&hash.finish());
    for budget in [0, 32, 4096] {
        let pack = Pack::unpack(&wire[..], budget).unwrap();
        let stats = scan_pack(&pack, &pack::oid(1, commit.as_bytes())).unwrap();
        assert_eq!(
            stats.total,
            crate::Counts {
                code: 2,
                comments: 2,
                blank: 1,
                files: 2
            }
        );
    }
    match Pack::read_limited(&wire[..], 10) {
        Err(err) => assert_eq!(err.kind(), std::io::ErrorKind::FileTooLarge),
        Ok(_) => panic!("oversized snapshot accepted"),
    }
    *wire.last_mut().unwrap() ^= 1;
    assert!(Pack::read(&wire[..]).is_err());
    assert!(Pack::read(&wire[..wire.len() / 2]).is_err());
}
