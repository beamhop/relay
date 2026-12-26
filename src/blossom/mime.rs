//! Which type a blob is, from its bytes, and how each type may be served.

pub const OCTETS: &str = "application/octet-stream";

const EXT: &[(&str, &str)] = &[
    ("image/jpeg", "jpg"), ("image/png", "png"), ("image/apng", "png"), ("image/gif", "gif"), ("image/webp", "webp"), ("image/avif", "avif"),
    ("image/heic", "heic"), ("image/heif", "heif"), ("image/svg+xml", "svg"), ("image/bmp", "bmp"), ("image/tiff", "tiff"), ("image/x-icon", "ico"),
    ("image/vnd.microsoft.icon", "ico"), ("image/jxl", "jxl"), ("video/mp4", "mp4"), ("video/x-m4v", "m4v"), ("video/webm", "webm"),
    ("video/quicktime", "mov"), ("video/x-matroska", "mkv"), ("video/matroska", "mkv"), ("video/mpeg", "mpeg"), ("video/ogg", "ogv"),
    ("video/x-msvideo", "avi"), ("video/vnd.avi", "avi"), ("video/3gpp", "3gp"), ("audio/mpeg", "mp3"), ("audio/mp4", "m4a"), ("audio/x-m4a", "m4a"),
    ("audio/aac", "aac"), ("audio/ogg", "ogg"), ("audio/opus", "opus"), ("audio/ogg; codecs=opus", "opus"), ("audio/wav", "wav"), ("audio/x-wav", "wav"),
    ("audio/vnd.wave", "wav"), ("audio/flac", "flac"), ("audio/x-flac", "flac"), ("audio/webm", "weba"), ("application/pdf", "pdf"),
    ("application/json", "json"), ("application/zip", "zip"), ("application/gzip", "gz"), ("application/x-tar", "tar"), ("application/epub+zip", "epub"),
    ("text/plain", "txt"), ("text/html", "html"), ("text/css", "css"), ("text/csv", "csv"), ("text/markdown", "md"), ("text/javascript", "js"),
];
pub fn ext(mime: &str) -> &'static str {
    EXT.iter().find(|e| e.0 == mime).map_or("bin", |e| e.1)
}
pub fn top(mime: &str) -> &str {
    mime.split('/').next().unwrap_or("")
}

/// `Image/PNG; x=y` → `image/png`; None when it isn't a type.
pub fn normalize(v: Option<&str>) -> Option<String> {
    let m = v?.split(';').next()?.trim().to_ascii_lowercase();
    let ok = |s: &str| s.starts_with(|c: char| c.is_ascii_alphanumeric()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b));
    m.split_once('/').is_some_and(|(a, b)| ok(a) && ok(b)).then_some(m)
}
/// `list` holds `*`, `*/*`, `image/*` and exact types; empty allows everything.
pub fn allowed(mime: &str, list: &[String]) -> bool {
    list.is_empty() || list.iter().map(|e| e.trim().to_ascii_lowercase()).any(|e| match e.strip_suffix("/*") {
        Some(t) => t == "*" || t == top(mime),
        None => e == "*" || e == mime,
    })
}

/// Passive media and plain text render safely from our origin; anything else is served as a download.
pub fn inline_safe(mime: &str) -> bool {
    !mime.contains("xml") && (matches!(top(mime), "image" | "video" | "audio") || mime == "text/plain" || mime == "application/pdf")
}
/// Nothing on this origin may be runnable: JavaScript goes out as text and WebAssembly as opaque bytes.
pub fn served_as(mime: &str) -> &str {
    let (_, sub) = mime.split_once('/').unwrap_or(("", mime));
    match sub.strip_prefix("x-").unwrap_or(sub) {
        s if s.starts_with("javascript") || matches!(s, "ecmascript" | "jscript" | "livescript" | "node") => "text/plain; charset=utf-8",
        "wasm" => OCTETS,
        _ => mime,
    }
}
/// Everything is sandboxed except audio and video, which browsers refuse to play in a sandboxed document.
pub fn csp(mime: &str) -> &'static str {
    if matches!(top(mime), "audio" | "video") && inline_safe(mime) { "default-src 'none'; media-src 'self'" } else { "default-src 'none'; sandbox" }
}
/// `Sec-Fetch-Dest` values of requests that would run the response as code.
pub fn is_script_dest(d: &str) -> bool {
    ["script", "worker", "sharedworker", "serviceworker", "audioworklet", "paintworklet", "xslt"].iter().any(|s| s.eq_ignore_ascii_case(d.trim()))
}

/// The first part of a blob as text, None when it isn't UTF-8.
fn text(d: &[u8]) -> Option<&str> {
    let d = &d[..d.len().min(64 << 10)];
    let s = match std::str::from_utf8(d) {
        Ok(s) => s,
        // a character cut off where we stopped looking
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&d[..e.valid_up_to()]).ok()?,
        Err(_) => return None,
    };
    (!s.contains('\0')).then_some(s)
}
/// A byte order mark, XML prolog, comments and one doctype may come before `<svg`.
fn is_svg(s: &str) -> bool {
    let mut s = s.trim_start_matches('\u{feff}').trim_start();
    if s.starts_with("<?xml") {
        match s.split_once("?>") {
            Some((p, rest)) if !p.contains('>') => s = rest.trim_start(),
            _ => return false,
        }
    }
    let mut doctype = false;
    loop {
        let rest = if let Some(c) = s.strip_prefix("<!--") {
            c.split_once("-->")
        } else if !doctype && s.get(..9).is_some_and(|d| d.eq_ignore_ascii_case("<!doctype")) {
            doctype = true;
            s.split_once('>')
        } else {
            break;
        };
        match rest {
            Some((_, r)) => s = r.trim_start(),
            None => return false,
        }
    }
    let b = s.as_bytes();
    b.len() > 4 && b[..4].eq_ignore_ascii_case(b"<svg") && (b[4].is_ascii_whitespace() || matches!(b[4], b'>' | b'/'))
}

/// The type for bytes `sniff` didn't recognise. A declared type is only believed for text: real media has signatures,
/// so a script behind a junk prefix labelled image/png becomes octet-stream.
pub fn unrecognised(d: &[u8], declared: Option<&str>) -> String {
    match text(d) {
        Some(t) if is_svg(t) => "image/svg+xml".into(),
        Some(_) => declared.filter(|m| m.starts_with("text/") || *m == "application/json").unwrap_or(OCTETS).into(),
        None => OCTETS.into(),
    }
}
pub fn sniff(d: &[u8]) -> Option<&'static str> {
    let m = signature(d, 0)?;
    Some(if m == "application/xml" && text(d).is_some_and(is_svg) { "image/svg+xml" } else { m })
}

/// (offset, bytes, type), in the order they're tried
const TABLE: &[(usize, &[u8], &str)] = &[
    (0, b"BM", "image/bmp"), (0, b"\x0b\x77", "audio/vnd.dolby.dd-raw"), (0, b"\x78\x01", "application/x-apple-diskimage"),
    (0, b"MZ", "application/x-msdownload"), (0, b"%!", "application/postscript"), (0, b"\x1f\xa0", "application/x-compress"),
    (0, b"\x1f\x9d", "application/x-compress"), (0, b"\xc7\x71", "application/x-cpio"), (0, b"\x60\xea", "application/x-arj"),
    (0, b"GIF", "image/gif"), (0, b"II\xbc", "image/vnd.ms-photo"), (0, b"\x1f\x8b\x08", "application/gzip"), (0, b"BZh", "application/x-bzip2"),
    (0, b"MP+", "audio/x-musepack"), (0, b"CWS", "application/x-shockwave-flash"), (0, b"FWS", "application/x-shockwave-flash"),
    (0, b"\xff\xd8\xff\xf7", "image/jls"), (0, b"\xff\xd8\xff", "image/jpeg"), (0, b"Obj\x01", "application/avro"), (0, b"FLIF", "image/flif"),
    (0, b"8BPS", "image/vnd.adobe.photoshop"), (0, b"MPCK", "audio/x-musepack"), (0, b"FORM", "audio/aiff"), (0, b"caff\x00\x01", "audio/x-caf"),
    (0, b"icns", "image/icns"), (0, b"PK\x05\x06", "application/zip"), (0, b"PK\x07\x08", "application/zip"), (0, b"MThd", "audio/midi"),
    (0, b"wOFF", "font/woff"), (0, b"wOF2", "font/woff2"), (0, b"\xd4\xc3\xb2\xa1", "application/vnd.tcpdump.pcap"),
    (0, b"\xa1\xb2\xc3\xd4", "application/vnd.tcpdump.pcap"), (0, b"DSD ", "audio/x-dsf"), (0, b"LZIP", "application/lzip"),
    (0, b"fLaC", "audio/flac"), (0, b"BPG\xfb", "image/bpg"), (0, b"wvpk", "audio/wavpack"), (0, b"%PDF", "application/pdf"),
    (0, b"\0asm", "application/wasm"), (0, b"MAC ", "audio/ape"), (0, b"SQLi", "application/x-sqlite3"), (0, b"NES\x1a", "application/x-nintendo-nes-rom"),
    (0, b"Cr24", "application/x-google-chrome-extension"), (0, b"MSCF", "application/vnd.ms-cab-compressed"), (0, b"ISc(", "application/vnd.ms-cab-compressed"),
    (0, b"\xed\xab\xee\xdb", "application/x-rpm"), (0, b"\xc5\xd0\xd3\xc6", "application/eps"), (0, b"\x28\xb5\x2f\xfd", "application/zstd"),
    (0, b"\x7fELF", "application/x-elf"), (0, b"!BDN", "application/vnd.ms-outlook"), (0, b"PAR1", "application/vnd.apache.parquet"),
    (0, b"PARE", "application/vnd.apache.parquet"), (0, b"ttcf", "font/collection"), (0, b"\xfe\xed\xfa\xce", "application/x-mach-binary"),
    (0, b"\xfe\xed\xfa\xcf", "application/x-mach-binary"), (0, b"\xce\xfa\xed\xfe", "application/x-mach-binary"),
    (0, b"\xcf\xfa\xed\xfe", "application/x-mach-binary"), (0, b"\x04\x22\x4d\x18", "application/x-lz4"), (0, b"regf", "application/x-ft-windows-registry-hive"),
    (0, b"$FL2", "application/x-spss-sav"), (0, b"$FL3", "application/x-spss-sav"), (0, b"OTTO\0", "font/otf"), (0, b"#!AMR", "audio/amr"),
    (0, b"{\\rtf", "application/rtf"), (0, b"FLV\x01", "video/x-flv"), (0, b"IMPM", "audio/x-it"),
    (0, b"ITSF", "application/vnd.ms-htmlhelp"), (0, b"\xca\xfe\xba\xbe\0\0\0", "application/x-mach-binary"),
    (0, b".RMF", "application/vnd.rn-realmedia"), (0, b"DRACO", "application/x-ft-draco"), (0, b"\xfd7zXZ\0", "application/x-xz"),
    (0, b"<?xml ", "application/xml"), (0, b"7z\xbc\xaf\x27\x1c", "application/x-7z-compressed"), (0, b"Rar!\x1a\x07", "application/x-rar-compressed"),
    (0, b"solid ", "model/stl"), (0, b"AC10", "image/vnd.dwg"), (0, b"070707", "application/x-cpio"), (0, b"BLENDER", "application/x-blender"),
    (0, b"!<arch>\ndebian-binary", "application/x-deb"), (0, b"!<arch>", "application/x-unix-archive"), (0, b"WEBVTT\n", "text/vtt"),
    (0, b"WEBVTT\r", "text/vtt"), (0, b"WEBVTT\t", "text/vtt"), (0, b"WEBVTT ", "text/vtt"), (0, b"ARROW1\0\0", "application/vnd.apache.arrow.file"),
    (0, b"glTF\x02\0\0\0", "model/gltf-binary"), (4, b"free", "video/quicktime"), (4, b"mdat", "video/quicktime"), (4, b"moov", "video/quicktime"),
    (4, b"wide", "video/quicktime"), (0, b"IIRO\x08\0\0\0\x18", "image/x-olympus-orf"), (0, b"gimp xcf ", "image/x-xcf"),
    (0, b"REGEDIT4\r\n", "application/x-ms-regedit"), (0, b"IIU\0\x18\0\0\0\x88\xe7\x74\xd8", "image/x-panasonic-rw2"),
    (0, b"\xabKTX 11\xbb\r\n\x1a\n", "image/ktx"), (2, b"\x27\x0a\0\0\0\0\0\0\0\0\0\0", "application/x-esri-shape"), (0, b"\xff\x4f\xff\x51", "image/j2c"),
    (0, b"\xff\x0a", "image/jxl"), (0, b"\0\0\0\x0cJXL \r\n\x87\n", "image/jxl"), (0, b"\xfe\xff\0<\0?\0x\0m\0l\0 ", "application/xml"),
    (0, b"\xff\xfe<\0?\0x\0m\0l\0 \0", "application/xml"), (0, b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1", "application/x-cfb"),
    (36, b"acsp", "application/vnd.iccprofile"), (7, b"**ACE", "application/x-ace-compressed"), (0, b"BEGIN:VCARD", "text/vcard"),
    (0, b"BEGIN:VCALENDAR", "text/calendar"), (0, b"FUJIFILMCCD-RAW", "image/x-fujifilm-raf"), (0, b"Extended Module:", "audio/x-xm"),
    (0, b"Creative Voice File", "audio/x-voc"), (0, b"\x06\x0e\x2b\x34\x02\x05\x01\x01\x0d\x01\x02\x01\x01\x02", "application/mxf"), (44, b"SCRM", "audio/x-s3m"),
    (60, b"BOOKMOBI", "application/x-mobipocket-ebook"), (128, b"DICM", "application/dicom"),
    (0, b"\x4c\0\0\0\x01\x14\x02\0\0\0\0\0\xc0\0\0\0\0\0\0\x46", "application/x-ms-shortcut"), (0, b"book\0\0\0\0mark\0\0\0\0", "application/x-ft-apple.alias"),
    (0, b"Kaydara FBX Binary  \0", "application/x-ft-fbx"), (0, b"\x06\x06\xed\xf5\xd8\x1d\x46\xe5\xbd\x31\xef\xe7\xfe\x74\xb7\x1d", "application/x-indesign"),
    (257, b"ustar\0", "application/x-tar"), (257, b"ustar ", "application/x-tar"), (0, b"-----BEGIN PGP MESSAGE-----", "application/pgp-encrypted"),
    (32_769, b"CD001", "application/x-iso9660-image"), (0, b"\0\0\x01\xb3", "video/mpeg"), (0, b"\0\x01\0\0\0", "font/ttf"),
    (0, b"\0\0\x01\0", "image/x-icon"), (0, b"\0\0\x02\0", "image/x-icon"),
];

fn signature(d: &[u8], depth: u8) -> Option<&'static str> {
    let has = |at: usize, s: &[u8]| d.get(at..).is_some_and(|d| d.starts_with(s));
    // containers whose type is further in
    if has(0, b"\xef\xbb\xbf") {
        return if depth < 4 { signature(&d[3..], depth + 1) } else { None };
    }
    if has(0, b"ID3") && d.len() >= 10 {
        let n = 10 + d[6..10].iter().fold(0usize, |n, b| n << 7 | (b & 0x7f) as usize);
        return match d.get(n..) {
            None => Some("audio/mpeg"),
            Some(r) if depth < 4 => signature(r, depth + 1),
            _ => None,
        };
    }
    if has(0, b"%!PS-Adobe-") && has(14, b" EPSF-") {
        return Some("application/eps");
    }
    if has(0, b"PK\x03\x04") {
        return Some(zip(d));
    }
    if has(0, b"OggS") {
        let t = d.get(28..)?;
        return Some(match t {
            _ if t.starts_with(b"OpusHead") => "audio/ogg; codecs=opus",
            _ if t.starts_with(b"\x80theora") || t.starts_with(b"\x01video\0") => "video/ogg",
            _ if t.starts_with(b"\x7fFLAC") || t.starts_with(b"Speex  ") || t.starts_with(b"\x01vorbis") => "audio/ogg",
            _ => "application/ogg",
        });
    }
    if let Some(t) = tiff(d) {
        return Some(t);
    }
    if has(0, b"\x1a\x45\xdf\xa3") {
        return ebml(d);
    }
    if has(0, b"\x89PNG\r\n\x1a\n") {
        return png(d);
    }
    if has(0, b"\0\0\x01\xba") {
        return Some(match d.get(4) {
            Some(b) if b & 0xf1 == 0x21 => "video/MP1S",
            Some(b) if b & 0xc4 == 0x44 => "video/MP2P",
            _ => "video/mpeg",
        });
    }
    if has(4, b"ftyp") && d.get(8).is_some_and(|b| b & 0x60 != 0) {
        let brand = String::from_utf8_lossy(d.get(8..12)?).replace('\0', " ");
        return Some(match brand.trim() {
            "avif" | "avis" => "image/avif",
            "mif1" => "image/heif",
            "msf1" => "image/heif-sequence",
            "heic" | "heix" => "image/heic",
            "hevc" | "hevx" => "image/heic-sequence",
            "qt" => "video/quicktime",
            "M4V" | "M4VH" | "M4VP" => "video/x-m4v",
            "M4B" | "F4A" | "F4B" => "audio/mp4",
            "M4A" => "audio/x-m4a",
            "crx" => "image/x-canon-cr3",
            b if b.starts_with("3g2") => "video/3gpp2",
            b if b.starts_with("3g") => "video/3gpp",
            _ => "video/mp4",
        });
    }
    if has(0, b"RIFF") {
        match d.get(8..12) {
            Some(b"WEBP") => return Some("image/webp"),
            Some(b"WAVE") => return Some("audio/wav"),
            Some(b"QLCM") => return Some("audio/qcelp"),
            Some(t) if t.starts_with(b"AVI") => return Some("video/vnd.avi"),
            _ => {}
        }
    }
    if has(0, b"\x30\x26\xb2\x75\x8e\x66\xcf\x11\xa6\xd9") {
        return Some(asf(d));
    }
    if has(0, b"\0\0\0\x0cjP  \r\n\x87\n") {
        return match d.get(20..24)? {
            b"jp2 " => Some("image/jp2"),
            b"jpx " => Some("image/jpx"),
            b"jpm " => Some("image/jpm"),
            b"mjp2" => Some("image/mj2"),
            _ => None,
        };
    }
    if has(0, b"FRM8") && has(12, b"DSD ") {
        return Some("audio/x-dff");
    }
    if (has(0, b"G") && has(188, b"G")) || (has(4, b"G") && has(196, b"G")) {
        return Some("video/mp2t");
    }
    if let Some([b'-', b'l', b'h' | b'z', _, b'-']) = d.get(2..7) {
        return Some("application/x-lzh-compressed");
    }
    if let Some(t) = TABLE.iter().find(|t| has(t.0, t.1)) {
        return Some(t.2);
    }
    if has(0, b"\xca\xfe\xba\xbe") {
        return Some("application/java-vm");
    }
    mpeg_audio(d)
}

fn mpeg_audio(d: &[u8]) -> Option<&'static str> {
    let h = d.get(..4)?;
    if h[0] != 0xff || h[1] & 0xe0 != 0xe0 {
        return None;
    }
    if h[1] & 0x16 == 0x10 {
        return Some("audio/aac");
    }
    // reserved versions, bitrates and rates; FFFE is also a UTF-16 byte order mark
    let bad = h[1] == 0xfe || h[1] & 0x18 == 0x08 || h[2] & 0xf0 == 0xf0 || h[2] & 0x0c == 0x0c || h[1] & 0x06 == 0;
    (!bad).then_some("audio/mpeg")
}

fn tiff(d: &[u8]) -> Option<&'static str> {
    let be = match d.get(..2)? {
        b"II" => false,
        b"MM" => true,
        _ => return None,
    };
    let u16_at = |i: usize| d.get(i..i + 2).map(|b| if be { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) });
    match u16_at(2)? {
        43 => return Some("image/tiff"),
        42 => {}
        _ => return None,
    }
    if d.get(8..10) == Some(b"CR") {
        return Some("image/x-canon-cr2");
    }
    if matches!((u16_at(8)?, u16_at(10)?), (0x1c, 0xfe) | (0x1f, 0x0b)) {
        return Some("image/x-nikon-nef");
    }
    let b: [u8; 4] = d.get(4..8)?.try_into().ok()?;
    let ifd = if be { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) } as usize;
    for i in 0..u16_at(ifd)?.min(512) as usize {
        match u16_at(ifd + 2 + i * 12)? {
            50_341 => return Some("image/x-sony-arw"),
            50_706 => return Some("image/x-adobe-dng"),
            _ => {}
        }
    }
    Some("image/tiff")
}

fn ebml(d: &[u8]) -> Option<&'static str> {
    let field = |at: usize| -> Option<(u64, usize)> {
        let n = d.get(at)?.leading_zeros() as usize + 1;
        (n <= 8).then_some(())?;
        Some((d.get(at..at + n)?.iter().fold(0, |v, b| v << 8 | *b as u64), n))
    };
    let mut at = 4 + field(4)?.1;
    for _ in 0..64 {
        let (id, n) = field(at)?;
        let (len, m) = field(at + n)?;
        // the size's marker bit
        let len = (len ^ 1u64.checked_shl(7 * m as u32)?) as usize;
        at += n + m;
        if id == 0x4282 {
            return match d.get(at..at.checked_add(len)?)?.split(|b| *b == 0).next()? {
                b"webm" => Some("video/webm"),
                b"matroska" => Some("video/matroska"),
                _ => None,
            };
        }
        at = at.checked_add(len)?;
    }
    None
}

/// Animated when `acTL` comes before the image data.
fn png(d: &[u8]) -> Option<&'static str> {
    if d.get(12..16) != Some(b"IHDR") && d.get(12..16) != Some(b"CgBI") {
        return None;
    }
    let mut at = 8usize;
    for _ in 0..512 {
        let Some(h) = d.get(at..at + 8) else { break };
        match &h[4..] {
            b"IDAT" => break,
            b"acTL" => return Some("image/apng"),
            _ => at += 12 + u32::from_be_bytes(h[..4].try_into().unwrap()) as usize,
        }
    }
    Some("image/png")
}

fn asf(d: &[u8]) -> &'static str {
    let mut at = 30usize;
    for _ in 0..512 {
        let Some(h) = d.get(at..at + 40) else { break };
        if h[..16] == *b"\x91\x07\xdc\xb7\xb7\xa9\xcf\x11\x8e\xe6\x00\xc0\x0c\x20\x53\x65" {
            return match &h[24..28] {
                b"\x40\x9e\x69\xf8" => "audio/x-ms-asf",
                b"\xc0\xef\x19\xbc" => "video/x-ms-asf",
                _ => break,
            };
        }
        match at.checked_add(u64::from_le_bytes(h[16..24].try_into().unwrap()) as usize) {
            Some(n) if n > at => at = n,
            _ => break,
        }
    }
    "application/vnd.ms-asf"
}

/// Office files, e-books and packages, told apart by the names of their first entries.
fn zip(d: &[u8]) -> &'static str {
    const ZIP: &str = "application/zip";
    let mut at = 0usize;
    let mut office = ZIP;
    for _ in 0..1024 {
        let Some(h) = d.get(at..at + 30).filter(|h| h.starts_with(b"PK\x03\x04")) else { break };
        let n = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]) as usize;
        let size = u32::from_le_bytes(h[18..22].try_into().unwrap()) as usize;
        let data = at + 30 + n(26) + n(28);
        let name = d.get(at + 30..at + 30 + n(26)).unwrap_or(b"");
        match name {
            b"mimetype" => {
                let m = d.get(data..data + size.min(100)).unwrap_or(b"").trim_ascii();
                const KNOWN: &[&str] = &["application/epub+zip", "application/vnd.oasis.opendocument.text", "application/vnd.oasis.opendocument.spreadsheet",
                    "application/vnd.oasis.opendocument.presentation", "application/vnd.oasis.opendocument.graphics"];
                return KNOWN.iter().find(|k| k.as_bytes() == m).copied().unwrap_or(ZIP);
            }
            b"META-INF/MANIFEST.MF" => return "application/java-archive",
            b"META-INF/mozilla.rsa" => return "application/x-xpinstall",
            _ if name.starts_with(b"classes") && name.ends_with(b".dex") => return "application/vnd.android.package-archive",
            _ if name.starts_with(b"word/") => office = "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            _ if name.starts_with(b"ppt/") => office = "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            _ if name.starts_with(b"xl/") => office = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            _ if name.starts_with(b"3D/") && name.ends_with(b".model") => office = "model/3mf",
            _ => {}
        }
        // bit 3: the size comes after the data, so look for the next entry
        at = if h[6] & 8 != 0 && size == 0 {
            match d.get(data..).and_then(|r| memchr::memmem::find(&r[..r.len().min(1 << 20)], b"PK\x03\x04")) {
                Some(i) => data + i,
                None => break,
            }
        } else {
            data + size
        };
    }
    office
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sniffing() {
        for (d, want) in [
            (&b"\xff\xd8\xff\xe0"[..], Some("image/jpeg")), (b"\0\0\0\x18ftypisom\0\0", Some("video/mp4")), (b"\0\0\0\x18ftypheic", Some("image/heic")),
            (b"RIFF\0\0\0\0WEBPVP8 ", Some("image/webp")), (b"\xff\xfb\x90\x64", Some("audio/mpeg")), (b"\xff\xf1\x50\x80", Some("audio/aac")),
            (b"ID3\x04\0\0\0\0\0\x02xx\xff\xfb\x90\x64", Some("audio/mpeg")), (b"%PDF-1.7", Some("application/pdf")),
            (b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01\x42\x82\x84webm", Some("video/webm")), (b"II*\0\x08\0\0\0\0\0\0\0", Some("image/tiff")),
            (b"<?xml version=\"1.0\"?><!-- a --><svg >", Some("image/svg+xml")), (b"<?xml version=\"1.0\"?><rss/>", Some("application/xml")),
            (b"<!doctype html><script>", None), (b"plain", None), (b"", None), (b"\xff\xfeh\0i\0", None),
        ] {
            assert_eq!(sniff(d), want, "{}", String::from_utf8_lossy(d));
        }
        assert_eq!(unrecognised(b"\xef\xbb\xbf<!-- x --><!DOCTYPE svg><svg/>", Some("text/plain")), "image/svg+xml");
        assert_eq!(unrecognised(b"<html>", Some("text/html")), "text/html");
        assert_eq!(unrecognised(b"<html>", Some("image/png")), OCTETS);
        assert_eq!(unrecognised(b"a\xff", Some("text/plain")), OCTETS);
        // never a panic, whatever the bytes
        for t in TABLE {
            for n in 0..64 {
                let mut d = vec![0xffu8; t.0 + n];
                let end = d.len().min(t.0 + t.1.len());
                d[t.0..end].copy_from_slice(&t.1[..end - t.0]);
                let _ = sniff(&d);
            }
        }
    }
    #[test]
    fn rules() {
        assert_eq!(normalize(Some("Image/PNG; q=1")).as_deref(), Some("image/png"));
        assert_eq!(normalize(Some("nope")), None);
        let l = ["image/*".to_string(), "application/pdf".into()];
        assert!(allowed("image/png", &l) && allowed("application/pdf", &l) && !allowed("text/html", &l) && allowed("x/y", &["*/*".into()]) && allowed("x/y", &[]));
        assert_eq!(served_as("application/x-javascript"), "text/plain; charset=utf-8");
        assert_eq!(served_as("application/wasm"), OCTETS);
        assert!(!inline_safe("image/svg+xml") && !inline_safe("video/x+xml") && inline_safe("audio/ogg; codecs=opus"));
    }
}
