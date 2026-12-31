//! Stateless smart HTTP. Negotiate only HEAD; leave object decoding to the pack reader.
use std::fmt::Write;
use std::io::{self, Read};
use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig};
use ureq::{Agent, ResponseExt};

const INFO: &str = "/info/refs?service=git-upload-pack";
const ADVERTISEMENT: &str = "application/x-git-upload-pack-advertisement";
const RESULT: &str = "application/x-git-upload-pack-result";

pub(super) struct Remote {
    agent: Agent,
    endpoint: String,
    head: String,
    protocol: Protocol,
}

enum Protocol {
    V2,
    V0 {
        band: Option<&'static str>,
        ofs_delta: bool,
        no_progress: bool,
    },
}

impl Remote {
    pub(super) fn discover(url: &str) -> io::Result<Self> {
        Self::discover_within(url, Duration::from_secs(4 * 3600))
    }

    pub(super) fn discover_within(url: &str, budget: Duration) -> io::Result<Self> {
        let uri = url
            .parse::<ureq::http::Uri>()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        if !matches!(uri.scheme_str(), Some("http" | "https")) || url.contains(['?', '#']) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected an HTTP(S) Git clone URL without a query or fragment",
            ));
        }
        let agent: Agent = Agent::config_builder()
            .https_only(uri.scheme_str() == Some("https"))
            .tls_config(
                TlsConfig::builder()
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .user_agent(concat!("git/howmanylines-", env!("CARGO_PKG_VERSION")))
            .timeout_resolve(Some(Duration::from_secs(20)))
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_per_write(Some(Duration::from_secs(30)))
            .timeout_per_read(Some(budget.min(Duration::from_secs(300))))
            .timeout_global(Some(budget))
            .build()
            .into();
        let url = url.trim_end_matches('/');
        let get = |suffix: &str| {
            agent
                .get(format!("{url}{suffix}{INFO}"))
                .header("Git-Protocol", "version=2")
                .header("Accept", ADVERTISEMENT)
                .header("Cache-Control", "no-cache")
                .call()
        };
        // Keep exact clone paths (including hosts that don't use .git). Some web
        // frontends serve HTML or 404 for the suffixless form instead of redirecting.
        let mut response = get("");
        if !url.ends_with(".git")
            && !uri.path().trim_matches('/').is_empty()
            && (matches!(response, Err(ureq::Error::StatusCode(404)))
                || response
                    .as_ref()
                    .is_ok_and(|r| r.body().mime_type() != Some(ADVERTISEMENT)))
        {
            response = get(".git");
        }
        let response = response.map_err(ureq::Error::into_io)?;
        if response.body().mime_type() != Some(ADVERTISEMENT) {
            return Err(invalid("expected a Git smart HTTP advertisement"));
        }
        // Follow repository moves once during discovery, not by redirecting POSTs.
        let mut endpoint = response.get_uri().to_string();
        let base = endpoint
            .strip_suffix(INFO)
            .ok_or_else(|| invalid("unexpected Git discovery redirect"))?;
        endpoint.truncate(base.len());
        endpoint.push_str("/git-upload-pack");
        let (protocol, advertised_head) = advertisement(response.into_body().into_reader())?;
        let head = match advertised_head {
            Some(head) => head,
            None => {
                let request = v2_request("command=ls-refs", &["ref-prefix HEAD"]);
                find_head(protocol.post(&agent, &endpoint, &request)?)?
            }
        };
        Ok(Self {
            agent,
            endpoint,
            head,
            protocol,
        })
    }

    pub(super) fn head(&self) -> &str {
        &self.head
    }

    pub(super) fn pack(&self) -> io::Result<impl Read + '_> {
        let request = self.protocol.fetch_request(&self.head);
        let reader = self.protocol.post(&self.agent, &self.endpoint, &request)?;
        self.protocol.pack_stream(reader)
    }
}

impl Protocol {
    fn post(
        &self,
        agent: &Agent,
        endpoint: &str,
        request: &str,
    ) -> io::Result<ureq::BodyReader<'static>> {
        let mut post = agent
            .post(endpoint)
            .header("Content-Type", "application/x-git-upload-pack-request")
            .header("Accept", RESULT);
        if matches!(self, Self::V2) {
            post = post.header("Git-Protocol", "version=2");
        }
        let response = post
            .send(request.as_bytes())
            .map_err(ureq::Error::into_io)?;
        if response.body().mime_type() != Some(RESULT) {
            return Err(invalid("expected a Git upload-pack response"));
        }
        Ok(response.into_body().into_reader())
    }

    fn fetch_request(&self, head: &str) -> String {
        let mut want = format!("want {head}");
        match self {
            Self::V2 => v2_request(
                "command=fetch",
                &["no-progress", "ofs-delta", &want, "deepen 1", "done"],
            ),
            Self::V0 {
                band,
                ofs_delta,
                no_progress,
            } => {
                if let Some(sideband) = band {
                    want.push(' ');
                    want.push_str(sideband);
                }
                if *ofs_delta {
                    want.push_str(" ofs-delta");
                }
                if *no_progress {
                    want.push_str(" no-progress");
                }
                let mut out = String::with_capacity(128);
                packet(&mut out, &want);
                packet(&mut out, "deepen 1");
                out.push_str("0000");
                packet(&mut out, "done");
                out
            }
        }
    }

    fn pack_stream<R: Read>(&self, mut reader: R) -> io::Result<Pack<R>> {
        let mut buf = Vec::new();
        let mut frame = Frame::Band(0);
        // No haves: v0 terminates the shallow list with flush then NAK;
        // v2 terminates each optional section with a delimiter before packfile.
        loop {
            match (self, line(&mut reader, &mut buf)?) {
                (Self::V2, Data(b"packfile")) => break,
                (
                    Self::V2,
                    Delim | Data(b"shallow-info" | b"acknowledgments" | b"NAK" | b"ready"),
                ) => (),
                (Self::V0 { band, .. }, Data(b"NAK")) => {
                    if band.is_none() {
                        frame = Frame::Raw;
                    }
                    break;
                }
                (Self::V0 { .. }, Flush) => (),
                (_, Data(s)) if s.starts_with(b"shallow ") => (),
                _ => return Err(invalid("unexpected Git fetch response before packfile")),
            }
        }
        Ok(Pack { reader, frame })
    }
}

fn packet(out: &mut String, text: &str) {
    writeln!(out, "{:04x}{text}", text.len() + 5).unwrap();
}

fn v2_request(command: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(144);
    packet(&mut out, command);
    out.push_str("0001");
    for arg in args {
        packet(&mut out, arg);
    }
    out.push_str("0000");
    out
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn remote_error(message: &[u8]) -> io::Error {
    io::Error::other(format!(
        "git-upload-pack: {}",
        String::from_utf8_lossy(message).trim_end()
    ))
}

fn length(reader: &mut impl Read) -> io::Result<usize> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let mut n = 0;
    for byte in header {
        let digit = char::from(byte)
            .to_digit(16)
            .ok_or_else(|| invalid("invalid Git packet header"))?;
        n = n * 16 + digit as usize;
    }
    match n {
        0 | 1 | 5..=65520 => Ok(n),
        _ => Err(invalid("invalid Git packet length")),
    }
}

enum Packet<'a> {
    Flush,
    Delim,
    Data(&'a [u8]),
}
use Packet::*;

fn line<'a>(reader: &mut impl Read, buf: &'a mut Vec<u8>) -> io::Result<Packet<'a>> {
    match length(reader)? {
        0 => Ok(Flush),
        1 => Ok(Delim),
        n => {
            buf.resize(n - 4, 0);
            reader.read_exact(buf)?;
            let text = buf.strip_suffix(b"\n").unwrap_or(buf);
            if let Some(error) = text.strip_prefix(b"ERR ") {
                return Err(remote_error(error));
            }
            Ok(Data(text))
        }
    }
}

fn check_format(cap: &[u8]) -> io::Result<()> {
    if cap.starts_with(b"object-format=") && cap != b"object-format=sha1" {
        return Err(invalid("only SHA-1 Git repositories are supported"));
    }
    Ok(())
}

// Only v0 advertises HEAD inline. Never retain a list of all refs.
fn advertisement(mut reader: impl Read) -> io::Result<(Protocol, Option<String>)> {
    let mut buf = Vec::new();
    let mut first = line(&mut reader, &mut buf)?;
    if matches!(first, Data(b"# service=git-upload-pack")) {
        if !matches!(line(&mut reader, &mut buf)?, Flush) {
            return Err(invalid("missing Git service header flush"));
        }
        first = line(&mut reader, &mut buf)?;
    }
    let no_shallow = "remote does not support shallow Git fetches";
    if matches!(first, Data(b"version 2")) {
        let mut ls_refs = false;
        let mut shallow = false;
        loop {
            match line(&mut reader, &mut buf)? {
                Flush => break,
                Delim => return Err(invalid("unexpected Git capability delimiter")),
                Data(cap) => {
                    check_format(cap)?;
                    ls_refs |= cap == b"ls-refs" || cap.starts_with(b"ls-refs=");
                    if let Some(features) = cap.strip_prefix(b"fetch=") {
                        shallow = features.split(|&b| b == b' ').any(|f| f == b"shallow");
                    }
                }
            }
        }
        if !ls_refs {
            return Err(invalid("remote does not support ls-refs"));
        }
        if !shallow {
            return Err(invalid(no_shallow));
        }
        return Ok((Protocol::V2, None));
    }
    let Data(first) = first else {
        return Err(invalid("remote has no HEAD"));
    };
    let mut parts = first.splitn(2, |&b| b == 0);
    let reference = parts.next().unwrap();
    let caps = parts
        .next()
        .ok_or_else(|| invalid("missing Git capabilities"))?;
    let mut band = None;
    let mut ofs_delta = false;
    let mut no_progress = false;
    let mut shallow = false;
    for cap in caps.split(|&b| b == b' ') {
        match cap {
            b"shallow" => shallow = true,
            b"side-band-64k" => band = Some("side-band-64k"),
            b"side-band" if band.is_none() => band = Some("side-band"),
            b"ofs-delta" => ofs_delta = true,
            b"no-progress" => no_progress = true,
            _ => check_format(cap)?,
        }
    }
    if !shallow {
        return Err(invalid(no_shallow));
    }
    let head = match head_ref(reference)? {
        Some(id) => id,
        None => find_head(reader)?,
    };
    Ok((
        Protocol::V0 {
            band,
            ofs_delta,
            no_progress,
        },
        Some(head),
    ))
}

fn find_head(mut reader: impl Read) -> io::Result<String> {
    let mut buf = Vec::new();
    while let Data(reference) = line(&mut reader, &mut buf)? {
        if let Some(id) = head_ref(reference)? {
            return Ok(id);
        }
    }
    Err(invalid("remote has no HEAD"))
}

fn head_ref(reference: &[u8]) -> io::Result<Option<String>> {
    let mut fields = reference.split(|&b| b == b' ');
    let oid = fields.next().unwrap();
    if fields.next() != Some(b"HEAD") {
        return Ok(None);
    }
    if oid.len() != 40 || !oid.iter().all(u8::is_ascii_hexdigit) || oid == [b'0'; 40] {
        return Err(invalid("invalid or unborn Git HEAD"));
    }
    Ok(Some(std::str::from_utf8(oid).unwrap().to_ascii_lowercase()))
}

struct Pack<R> {
    reader: R,
    frame: Frame,
}

enum Frame {
    Raw,
    Band(usize),
    Finished,
}

impl<R: Read> Read for Pack<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            match self.frame {
                Frame::Finished => return Ok(0),
                Frame::Raw => return self.reader.read(out),
                Frame::Band(0) => (),
                Frame::Band(remaining) => {
                    // Decode channel 1 directly into the pack consumer's buffer.
                    let limit = remaining.min(out.len());
                    let n = self.reader.read(&mut out[..limit])?;
                    if n == 0 {
                        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
                    }
                    self.frame = Frame::Band(remaining - n);
                    return Ok(n);
                }
            }
            let len = length(&mut self.reader)?;
            if len == 0 {
                self.frame = Frame::Finished;
                return Ok(0);
            }
            if len == 1 {
                return Err(invalid("unexpected Git pack delimiter"));
            }
            let mut channel = [0];
            self.reader.read_exact(&mut channel)?;
            let n = len - 5;
            match channel[0] {
                1 => self.frame = Frame::Band(n),
                2 => {
                    io::copy(&mut self.reader.by_ref().take(n as u64), &mut io::sink())?;
                }
                3 => {
                    let mut error = vec![0; n];
                    self.reader.read_exact(&mut error)?;
                    return Err(remote_error(&error));
                }
                _ => return Err(invalid("unknown Git sideband channel")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "abcdef0123456789abcdef0123456789abcdef01";

    #[test]
    fn v2_filters_refs_and_requires_shallow_sha1() {
        let mut caps = String::new();
        packet(&mut caps, "version 2");
        packet(&mut caps, "ls-refs=unborn");
        packet(&mut caps, "fetch=filter shallow wait-for-done");
        caps.push_str("0000");
        let (protocol, advertised) = advertisement(caps.as_bytes()).unwrap();
        assert!(advertised.is_none());
        let mut refs = String::new();
        packet(&mut refs, &format!("{ID} refs/heads/HEAD"));
        packet(
            &mut refs,
            &format!("{} HEAD symref-target:refs/heads/main", ID.to_uppercase()),
        );
        refs.push_str("0000");
        assert_eq!(find_head(refs.as_bytes()).unwrap(), ID);
        let request = protocol.fetch_request(ID);
        assert!(request.contains("000ddeepen 1\n0009done\n0000"));
        assert!(!request.contains("thin-pack"));
        assert!(advertisement(caps.replace("shallow", "unknown").as_bytes()).is_err());
        caps.truncate(caps.len() - 4);
        packet(&mut caps, "object-format=sha256");
        caps.push_str("0000");
        assert!(advertisement(caps.as_bytes()).is_err());
    }

    #[test]
    fn v0_selects_advertised_features_and_stops_at_head() {
        let mut ad = String::from("001e# service=git-upload-pack\n0000");
        packet(
            &mut ad,
            &format!("{ID} HEAD\0side-band-64k side-band shallow thin-pack ofs-delta"),
        );
        let (protocol, head) = advertisement(ad.as_bytes()).unwrap();
        assert_eq!(head.as_deref(), Some(ID));
        let request = protocol.fetch_request(ID);
        assert!(request.contains(&format!(
            "want {ID} side-band-64k ofs-delta\n000ddeepen 1\n00000009done\n"
        )));
        let wire = format!("0035shallow {ID}\n00000008NAK\n0009\x01PACK0000");
        let mut data = Vec::new();
        protocol
            .pack_stream(wire.as_bytes())
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, b"PACK");
    }

    #[test]
    fn v0_without_sideband_streams_raw_bytes_but_never_full_history() {
        let mut ad = String::new();
        packet(&mut ad, &format!("{ID} HEAD\0shallow"));
        let (protocol, _) = advertisement(ad.as_bytes()).unwrap();
        let mut pack = protocol
            .pack_stream(&b"00000008NAK\nPACK0000\0\xff"[..])
            .unwrap();
        let mut data = Vec::new();
        pack.read_to_end(&mut data).unwrap();
        assert_eq!(data, b"PACK0000\0\xff");
        assert!(advertisement(ad.replace("shallow", "unknown").as_bytes()).is_err());
    }

    #[test]
    fn sideband_preserves_binary_trailer_across_short_reads() {
        let wire = b"0011shallow-info\n0001000dpackfile\n0005\x020007\x01PA0007\x02.\n0009\x01CK\0\xff0007\x01\n\r0000";
        let mut pack = Protocol::V2.pack_stream(&wire[..]).unwrap();
        let mut bytes = [0; 8];
        for byte in &mut bytes {
            pack.read_exact(std::slice::from_mut(byte)).unwrap();
        }
        assert_eq!(&bytes, b"PACK\0\xff\n\r");
        assert_eq!(pack.read(&mut bytes).unwrap(), 0);
        assert_eq!(pack.read(&mut bytes).unwrap(), 0);
    }

    #[test]
    fn rejects_truncated_invalid_and_fatal_frames() {
        for tail in [
            "0009\x01PA",
            "000a\x03fatal",
            "0005\x04",
            "0003",
            "ffff",
            "+00a",
            "0006\x01x",
        ] {
            let wire = format!("000dpackfile\n{tail}");
            let mut pack = Protocol::V2.pack_stream(wire.as_bytes()).unwrap();
            assert!(pack.read_to_end(&mut Vec::new()).is_err());
        }
        assert!(find_head(&b"0010unborn HEAD\n0000"[..]).is_err());
        assert!(find_head(&b"0000"[..]).is_err());
    }
}
