//! WebSocket framing (RFC 6455) without per-connection buffers: parsing works on whatever slice was read, and
//! nothing is kept for a connection between complete messages.
use base64::Engine;
use sha1::Digest;

pub fn accept_key(key: &str) -> String {
    let mut h = sha1::Sha1::new();
    h.update(key.as_bytes());
    h.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64::engine::general_purpose::STANDARD.encode(h.finalize())
}

#[derive(Debug, PartialEq)]
pub enum Frame {
    /// opcode, fin, payload range (already unmasked), bytes consumed
    Ok { op: u8, fin: bool, start: usize, end: usize },
    /// more bytes are needed; the total once known
    Partial(usize),
    Bad(u16, &'static str),
}

/// Reads one client frame at the start of `b`, unmasking it in place.
pub fn parse(b: &mut [u8], max: usize) -> Frame {
    if b.len() < 2 {
        return Frame::Partial(6);
    }
    let (op, fin) = (b[0] & 15, b[0] & 0x80 != 0);
    if b[0] & 0x70 != 0 {
        return Frame::Bad(1002, "reserved bits set");
    }
    if b[1] & 0x80 == 0 {
        return Frame::Bad(1002, "client frames must be masked");
    }
    if !matches!(op, 0..=2 | 8..=10) {
        return Frame::Bad(1002, "unknown opcode");
    }
    let (len, head) = match b[1] & 0x7f {
        126 if b.len() < 4 => return Frame::Partial(8),
        126 => (u16::from_be_bytes([b[2], b[3]]) as u64, 4),
        127 if b.len() < 10 => return Frame::Partial(14),
        127 => (u64::from_be_bytes(b[2..10].try_into().unwrap()), 10),
        n => (n as u64, 2),
    };
    if op >= 8 && (len > 125 || !fin) {
        return Frame::Bad(1002, "bad control frame");
    }
    if len > max as u64 {
        return Frame::Bad(1009, "message too big");
    }
    let (start, end) = (head + 4, head + 4 + len as usize);
    if b.len() < end {
        return Frame::Partial(end);
    }
    let mask: [u8; 4] = b[head..head + 4].try_into().unwrap();
    unmask(&mut b[start..end], mask);
    Frame::Ok { op, fin, start, end }
}

fn unmask(b: &mut [u8], m: [u8; 4]) {
    let m8 = u64::from_ne_bytes([m[0], m[1], m[2], m[3], m[0], m[1], m[2], m[3]]);
    let (chunks, rest) = b.as_chunks_mut::<8>();
    for c in chunks {
        *c = (u64::from_ne_bytes(*c) ^ m8).to_ne_bytes();
    }
    for (i, x) in rest.iter_mut().enumerate() {
        *x ^= m[i & 3];
    }
}

pub fn header(out: &mut Vec<u8>, op: u8, len: usize) {
    out.push(0x80 | op);
    if len < 126 {
        out.push(len as u8);
    } else if len < 65536 {
        out.push(126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
}
pub fn text(out: &mut Vec<u8>, payload: &[u8]) {
    header(out, 1, payload.len());
    out.extend_from_slice(payload);
}
/// `["EVENT","sub",<event>]`; `sub` is the JSON-escaped subscription id.
pub fn event(out: &mut Vec<u8>, sub: &[u8], json: &[u8]) {
    header(out, 1, 13 + sub.len() + json.len());
    out.extend_from_slice(b"[\"EVENT\",\"");
    out.extend_from_slice(sub);
    out.extend_from_slice(b"\",");
    out.extend_from_slice(json);
    out.push(b']');
}
pub fn close(out: &mut Vec<u8>, code: u16, reason: &str) {
    let mut n = reason.len().min(120);
    while !reason.is_char_boundary(n) {
        n -= 1;
    }
    header(out, 8, 2 + n);
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(&reason.as_bytes()[..n]);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frames() {
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        let mask = [1, 2, 3, 4];
        let body: Vec<u8> = (0..200u8).collect();
        let mut f = vec![0x81, 0x80 | 126, 0, 200];
        f.extend_from_slice(&mask);
        f.extend(body.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
        assert_eq!(parse(&mut f[..100].to_vec(), 1000), Frame::Partial(208));
        assert!(matches!(parse(&mut f.clone(), 100), Frame::Bad(1009, _)));
        let Frame::Ok { op: 1, fin: true, start, end } = parse(&mut f, 1000) else { panic!() };
        assert_eq!(&f[start..end], &body[..]);
        assert!(matches!(parse(&mut [0x81, 0x01, 0], 9), Frame::Bad(1002, _)));
        let mut o = Vec::new();
        event(&mut o, b"s1", b"{\"a\":1}");
        assert_eq!(&o[2..], b"[\"EVENT\",\"s1\",{\"a\":1}]");
        assert_eq!(o[1] as usize, o.len() - 2);
    }
}
