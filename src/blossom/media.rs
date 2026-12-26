//! Thumbnails, and removing metadata from images. Both read the received file through a memory map, so its size never
//! shows up as memory of ours.
use image::{DynamicImage, ImageDecoder, ImageFormat, metadata::Orientation};
use std::borrow::Cow;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

const SIDE: u32 = 320;
/// Larger images get no thumbnail: a tiny file can declare a huge picture.
const MAX_PIXELS: u64 = 50_000_000;
/// Progressive JPEGs keep every coefficient until the end.
const MAX_PROGRESSIVE: u64 = 24_000_000;
const MAX_ALLOC: u64 = 128 << 20;

pub fn has_thumbnail(mime: &str) -> bool {
    matches!(mime, "image/jpeg" | "image/png" | "image/apng" | "image/webp" | "image/gif")
}

/// At most 320 pixels a side, as (bytes, type): lossless WebP for transparent or flat pictures, JPEG for photos.
pub fn thumbnail(p: &Path, mime: &str) -> Option<(Vec<u8>, &'static str)> {
    let (img, turn) = if mime == "image/jpeg" { jpeg(p)? } else { decode(p, mime)? };
    let mut img = if img.width() > SIDE || img.height() > SIDE { img.thumbnail(SIDE, SIDE) } else { img };
    img.apply_orientation(turn);
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let webp = |b: &[u8], c| {
        let mut out = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut out).encode(b, w, h, c).ok()?;
        Some(out)
    };
    if rgba.pixels().any(|p| p[3] != 255) {
        return Some((webp(&rgba, image::ExtendedColorType::Rgba8)?, "image/webp"));
    }
    let rgb = img.to_rgb8();
    let mut jpg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 80).encode(&rgb, w, h, image::ExtendedColorType::Rgb8).ok()?;
    match webp(&rgb, image::ExtendedColorType::Rgb8) {
        Some(b) if b.len() < jpg.len() => Some((b, "image/webp")),
        _ => Some((jpg, "image/jpeg")),
    }
}

/// Decodes at 1/8 to 1/1 scale, whatever is just large enough: a 12-megapixel photo takes under a megabyte.
fn jpeg(p: &Path) -> Option<(DynamicImage, Orientation)> {
    use jpeg_decoder::{CodingProcess, Decoder, PixelFormat};
    let mut d = Decoder::new(BufReader::new(File::open(p).ok()?));
    d.read_info().ok()?;
    let i = d.info()?;
    let px = i.width as u64 * i.height as u64;
    if px > if i.coding_process == CodingProcess::DctProgressive { MAX_PROGRESSIVE } else { MAX_PIXELS } {
        return None;
    }
    let (w, h) = d.scale(SIDE as u16, SIDE as u16).ok()?;
    let b = d.decode().ok()?;
    let (w, h) = (w as u32, h as u32);
    let img = match i.pixel_format {
        PixelFormat::L8 => DynamicImage::ImageLuma8(image::GrayImage::from_raw(w, h, b)?),
        PixelFormat::RGB24 => DynamicImage::ImageRgb8(image::RgbImage::from_raw(w, h, b)?),
        // the decoder has already undone Adobe's inversion
        PixelFormat::CMYK32 => {
            let rgb = b.as_chunks::<4>().0.iter().flat_map(|c| [0, 1, 2].map(|i| ((255 - c[i] as u32) * (255 - c[3] as u32) / 255) as u8)).collect();
            DynamicImage::ImageRgb8(image::RgbImage::from_raw(w, h, rgb)?)
        }
        _ => return None,
    };
    let turn = d.exif_data().and_then(Orientation::from_exif_chunk).unwrap_or(Orientation::NoTransforms);
    Some((img, turn))
}

fn decode(p: &Path, mime: &str) -> Option<(DynamicImage, Orientation)> {
    let f = match mime {
        "image/png" | "image/apng" => ImageFormat::Png,
        "image/webp" => ImageFormat::WebP,
        "image/gif" => ImageFormat::Gif,
        _ => return None,
    };
    let mut r = image::ImageReader::with_format(BufReader::new(File::open(p).ok()?), f);
    let mut l = image::Limits::default();
    l.max_alloc = Some(MAX_ALLOC);
    r.limits(l);
    let mut d = r.into_decoder().ok()?;
    let (w, h) = d.dimensions();
    if w as u64 * h as u64 > MAX_PIXELS {
        return None;
    }
    let turn = d.orientation().unwrap_or(Orientation::NoTransforms);
    Some((DynamicImage::from_decoder(d).ok()?, turn))
}

// ------------------------------------------------------------------ metadata

/// The file in pieces, without its metadata.
type Pieces<'a> = Vec<Cow<'a, [u8]>>;

/// Formats this can remove metadata from.
pub fn strippable(mime: &str) -> bool {
    matches!(mime, "image/jpeg" | "image/png" | "image/apng" | "image/webp")
}
/// Formats that often carry a location but can't be rewritten here: with metadata they're refused.
pub fn unstrippable(d: &[u8], mime: &str) -> bool {
    mime == "image/tiff" || (matches!(mime, "image/avif" | "image/heic" | "image/heif" | "image/heic-sequence" | "image/heif-sequence") && has_marker(d))
}

/// EXIF, XMP, IPTC, comments and text without touching the image data. None: nothing to remove, or malformed
/// (`leftover` tells which).
///
/// JPEG: APP1, APP13 and COM segments go, and everything after the first image's end (secondary images carry their own
/// EXIF). A rotation is kept, alone in a new EXIF segment. PNG: eXIf, tEXt, zTXt, iTXt and tIME. WebP: EXIF and XMP.
pub fn strip<'a>(d: &'a [u8], mime: &str) -> Option<Pieces<'a>> {
    match mime {
        "image/jpeg" => strip_jpeg(d),
        "image/png" | "image/apng" => strip_png(d),
        "image/webp" => strip_webp(d),
        _ => None,
    }
}

/// Whether metadata is still in there, as decoders read files the walkers here give up on.
pub fn leftover(d: &[u8], mime: &str) -> bool {
    (matches!(mime, "image/png" | "image/apng") && png_has_profile(d)) || (mime == "image/webp" && webp_has_metadata(d)) || has_marker(d)
}
fn has_marker(d: &[u8]) -> bool {
    // the rotation this kept isn't a leftover
    let kept = |p: usize| p >= 4 && d.get(p - 4..p + 32).is_some_and(|s| s == orientation_segment(s[28]));
    memchr::memmem::find_iter(d, b"Exif\0\0").any(|p| !kept(p)) || memchr::memmem::find(d, b"http://ns.adobe.com/xap/").is_some()
}

/// Ranges to leave out and what goes there instead, ascending.
#[derive(Default)]
struct Edits(Vec<(usize, usize, Vec<u8>)>);
impl Edits {
    fn drop(&mut self, from: usize, to: usize) {
        match self.0.last_mut() {
            Some(l) if l.1 == from => l.1 = to,
            _ => self.0.push((from, to, vec![])),
        }
    }
    fn apply(self, d: &[u8]) -> Pieces<'_> {
        let mut out: Pieces = Vec::with_capacity(self.0.len() + 2);
        let mut from = 0;
        for (a, b, new) in self.0 {
            out.push(d[from..a].into());
            if !new.is_empty() {
                out.push(new.into());
            }
            from = b;
        }
        out.push(d[from..].into());
        out
    }
}

/// Real files have tens; the cap bounds what hostile ones cost.
const MAX_SEGMENTS: usize = 4096;
const MAX_CHUNKS: usize = 100_000;

fn is_jpeg_metadata(marker: u8) -> bool {
    matches!(marker, 0xe1 | 0xed | 0xfe)
}

fn strip_jpeg(d: &[u8]) -> Option<Pieces<'_>> {
    if d.len() < 4 || d[..2] != [0xff, 0xd8] {
        return None;
    }
    let mut edits = Edits::default();
    let (mut found, mut turned, mut mpf) = (false, false, None);
    let mut i = 2;
    // None: truncated or malformed scan data, nothing known to follow
    let mut end = None;
    for n in 0.. {
        if i >= d.len() {
            break;
        }
        if d[i] != 0xff || n >= MAX_SEGMENTS {
            return None;
        }
        // fill bytes aren't kept
        let j = i + 1 + d[i + 1..].iter().position(|b| *b != 0xff)?;
        let start = j - 1;
        if start > i {
            edits.drop(i, start);
        }
        match d[j] {
            0xd9 => {
                end = Some(j + 1);
                break;
            }
            0xda => {
                end = scans_end(d, start, &mut edits, &mut found);
                break;
            }
            // these belong inside scan data
            0xd0..=0xd7 | 0x01 => return None,
            _ => {}
        }
        let len = u16::from_be_bytes([*d.get(j + 1)?, *d.get(j + 2)?]) as usize;
        let to = j + 1 + len;
        if len < 2 || to > d.len() {
            return None;
        }
        let payload = &d[j + 3..to];
        if is_jpeg_metadata(d[j]) {
            found = true;
            match exif_orientation(payload).filter(|o| *o != 1 && d[j] == 0xe1 && !turned) {
                Some(o) => {
                    turned = true;
                    edits.0.push((start, to, orientation_segment(o)));
                }
                None => edits.drop(start, to),
            }
        } else if d[j] == 0xe2 && mpf.is_none() && payload.starts_with(b"MPF\0") {
            mpf = Some((start, to));
        }
        i = to;
    }
    match end {
        Some(e) if e < d.len() => {
            // the index of the images that followed points nowhere now
            if let Some(m) = mpf {
                let at = edits.0.partition_point(|x| x.0 < m.0);
                edits.0.insert(at, (m.0, m.1, vec![]));
            }
            edits.drop(e, d.len());
        }
        _ if !found => return None,
        _ => {}
    }
    Some(edits.apply(d))
}

/// Just past the image's end marker, from its first scan at `i`. Metadata segments between scans are dropped too.
fn scans_end(d: &[u8], mut i: usize, edits: &mut Edits, found: &mut bool) -> Option<usize> {
    for _ in 0..MAX_SEGMENTS {
        let h = d.get(i..i + 4)?;
        let len = u16::from_be_bytes([h[2], h[3]]) as usize;
        let mut j = i + 2 + len;
        if len < 2 || j > d.len() {
            return None;
        }
        if is_jpeg_metadata(h[1]) {
            *found = true;
            edits.drop(i, j);
        }
        if h[1] == 0xda {
            loop {
                j += memchr::memchr(0xff, &d[j..])?;
                match *d.get(j + 1)? {
                    0x00 | 0xd0..=0xd7 | 0xff => j += 1,
                    _ => break,
                }
            }
        }
        while d.get(j..j + 2) == Some(&[0xff, 0xff]) {
            j += 1;
        }
        if *d.get(j)? != 0xff {
            return None;
        }
        match *d.get(j + 1)? {
            0xd9 => return Some(j + 2),
            0xd0..=0xd8 | 0x00 | 0x01 => return None,
            _ => i = j,
        }
    }
    None
}

/// Tag 0x0112 of an APP1 payload.
fn exif_orientation(p: &[u8]) -> Option<u8> {
    let t = p.strip_prefix(b"Exif\0\0")?;
    let le = match t.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |i: usize| t.get(i..i.checked_add(2)?).map(|b| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
    if u16_at(2)? != 42 {
        return None;
    }
    let b: [u8; 4] = t.get(4..8)?.try_into().ok()?;
    let ifd = if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) } as usize;
    for k in 0..u16_at(ifd)? as usize {
        let e = ifd + 2 + k * 12;
        if u16_at(e)? == 0x0112 {
            return if u16_at(e + 2)? == 3 { u8::try_from(u16_at(e + 8)?).ok().filter(|v| (1..=8).contains(v)) } else { None };
        }
    }
    None
}
fn orientation_segment(o: u8) -> Vec<u8> {
    let mut s = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    s.extend([o, 0, 0, 0, 0, 0, 0, 0]);
    s
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
fn be32(d: &[u8], i: usize) -> Option<usize> {
    Some(u32::from_be_bytes(d.get(i..i + 4)?.try_into().ok()?) as usize)
}
fn le32(d: &[u8], i: usize) -> Option<usize> {
    Some(u32::from_le_bytes(d.get(i..i + 4)?.try_into().ok()?) as usize)
}

fn strip_png(d: &[u8]) -> Option<Pieces<'_>> {
    d.strip_prefix(PNG)?;
    let mut edits = Edits::default();
    let mut i = 8;
    for n in 0.. {
        if i >= d.len() {
            break;
        }
        let end = i + 12 + be32(d, i)?;
        if end > d.len() || n >= MAX_CHUNKS {
            return None;
        }
        let kind = &d[i + 4..i + 8];
        if matches!(kind, b"eXIf" | b"tEXt" | b"zTXt" | b"iTXt" | b"tIME") {
            edits.drop(i, end);
        }
        i = end;
        if kind == b"IEND" {
            if i < d.len() {
                edits.drop(i, d.len());
            }
            break;
        }
    }
    (!edits.0.is_empty()).then(|| edits.apply(d))
}
/// An EXIF chunk, or a text chunk holding a whole EXIF, XMP or IPTC profile.
fn png_has_profile(d: &[u8]) -> bool {
    let mut i = 8;
    while let (Some(len), Some(kind)) = (be32(d, i), d.get(i + 4..i + 8)) {
        if kind == b"eXIf" {
            return true;
        }
        if matches!(kind, b"tEXt" | b"zTXt" | b"iTXt") {
            let key = d[i + 8..(i + 8 + len.min(80)).min(d.len())].to_ascii_lowercase();
            if key.starts_with(b"raw profile type ") || key.starts_with(b"xml:com.adobe.xmp") {
                return true;
            }
        }
        if kind == b"IEND" {
            break;
        }
        i += 12 + len;
    }
    false
}

fn strip_webp(d: &[u8]) -> Option<Pieces<'_>> {
    if d.get(..4)? != b"RIFF" || d.get(8..12)? != b"WEBP" {
        return None;
    }
    let riff = d.len().min(8 + le32(d, 4)?);
    let d = &d[..riff];
    // the RIFF size, known at the end
    let mut edits = Edits(vec![(4, 8, vec![])]);
    let mut dropped = 0;
    let mut i = 12;
    for n in 0.. {
        if i >= riff {
            break;
        }
        let size = le32(d, i + 4)?;
        if i + 8 + size > riff || n >= MAX_CHUNKS {
            return None;
        }
        let end = (i + 8 + size + (size & 1)).min(riff);
        match &d[i..i + 4] {
            b"EXIF" | b"XMP " => {
                edits.drop(i, end);
                dropped += end - i;
            }
            // clear the EXIF and XMP flags
            b"VP8X" if size > 0 => edits.0.push((i + 8, i + 9, vec![d[i + 8] & !0x0c])),
            _ => {}
        }
        i = end;
    }
    if dropped == 0 {
        return None;
    }
    edits.0[0].2 = ((riff - dropped - 8) as u32).to_le_bytes().to_vec();
    Some(edits.apply(d))
}
fn webp_has_metadata(d: &[u8]) -> bool {
    let mut i = 12;
    for _ in 0..MAX_CHUNKS {
        let (Some(kind), Some(size)) = (d.get(i..i + 4), le32(d, i + 4)) else { return false };
        if kind == b"EXIF" || kind == b"XMP " {
            return true;
        }
        i += 8 + size + (size & 1);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    fn strip_all(d: &[u8], mime: &str) -> Option<Vec<u8>> {
        strip(d, mime).map(|p| p.concat())
    }
    fn seg(marker: u8, body: &[u8]) -> Vec<u8> {
        [&[0xff, marker][..], &(body.len() as u16 + 2).to_be_bytes(), body].concat()
    }
    #[test]
    fn jpeg_metadata() {
        let exif = |o: u8| [b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".as_slice(), &[o], b"\0\0\0\0\0\0GPS-Leak"].concat();
        let scan = [seg(0xda, &[1, 2, 3]), vec![9, 9, 0xff, 0, 7, 0xff, 0xd0, 5, 0xff, 0xd9]].concat();
        let make = |parts: &[Vec<u8>]| [vec![0xff, 0xd8], parts.concat(), scan.clone()].concat();
        let app0 = seg(0xe0, b"JFIF\0");
        let clean = make(std::slice::from_ref(&app0));
        assert_eq!(strip_all(&clean, "image/jpeg"), None);
        assert_eq!(strip_all(&make(&[app0.clone(), seg(0xe1, &exif(1)), seg(0xfe, b"hi")]), "image/jpeg"), Some(clean.clone()));
        // a rotation stays, alone
        let turned = strip_all(&make(&[app0.clone(), seg(0xe1, &exif(6))]), "image/jpeg").unwrap();
        assert_eq!(turned, make(&[app0.clone(), orientation_segment(6)]));
        assert_eq!(exif_orientation(&turned[app0.len() + 6..]), Some(6));
        assert!(!leftover(&turned, "image/jpeg"));
        // a second image after the first, and its index, go
        let mpo = [make(&[app0.clone(), seg(0xe2, b"MPF\0xx")]), make(&[seg(0xe1, &exif(1))])].concat();
        assert_eq!(strip_all(&mpo, "image/jpeg"), Some(clean.clone()));
        // junk between segments: given up on, but noticed
        let bad = [vec![0xff, 0xd8, 0], seg(0xe1, &exif(1)), scan.clone()].concat();
        assert!(strip_all(&bad, "image/jpeg").is_none() && leftover(&bad, "image/jpeg") && !leftover(&clean, "image/jpeg"));
        for n in 0..mpo.len() {
            let _ = strip_all(&mpo[..n], "image/jpeg");
        }
    }
    #[test]
    fn png_and_webp_metadata() {
        let chunk = |k: &[u8], b: &[u8]| [&(b.len() as u32).to_be_bytes(), k, b, &[0; 4]].concat();
        let png = |mid: Vec<u8>| [PNG.to_vec(), chunk(b"IHDR", &[0; 13]), mid, chunk(b"IDAT", b"x"), chunk(b"IEND", b"")].concat();
        let full = [png([chunk(b"tEXt", b"Raw profile type exif\0x"), chunk(b"eXIf", b"MM")].concat()), b"junk".to_vec()].concat();
        assert!(leftover(&full, "image/png"));
        assert_eq!(strip_all(&full, "image/png"), Some(png(vec![])));
        assert_eq!(strip_all(&png(vec![]), "image/png"), None);
        let c = |k: &[u8], b: &[u8]| [k, &(b.len() as u32).to_le_bytes(), b, &[0][..b.len() & 1]].concat();
        let webp = |parts: Vec<u8>| [b"RIFF", &(parts.len() as u32 + 4).to_le_bytes()[..], b"WEBP", &parts].concat();
        let d = webp([c(b"VP8X", &[0x1c, 0, 0]), c(b"VP8L", b"abc"), c(b"EXIF", b"secret"), c(b"XMP ", b"s")].concat());
        assert!(leftover(&d, "image/webp"));
        assert_eq!(strip_all(&d, "image/webp"), Some(webp([c(b"VP8X", &[0x10, 0, 0]), c(b"VP8L", b"abc")].concat())));
        for n in 0..d.len() {
            let _ = (strip_all(&d[..n], "image/webp"), leftover(&d[..n], "image/webp"));
        }
        for n in 0..full.len() {
            let _ = (strip_all(&full[..n], "image/png"), leftover(&full[..n], "image/png"));
        }
    }
}
