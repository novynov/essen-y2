//! Bounded local ID3v2 synchronized lyrics fallback for files where FFmpeg exposes no timed text.
use reborn_core::lyrics::{self, Line, Lyrics};
use std::{fs::File, io::{Read, Seek, SeekFrom}, path::Path};

// Large embedded covers are skipped with seek rather than allocated or decoded.
const MAX_TAG: u64 = 32 * 1024 * 1024;
fn syncsafe(b: &[u8]) -> Option<u32> {
    if b.len() != 4 || b.iter().any(|v| v & 0x80 != 0) { return None; }
    Some(b.iter().fold(0, |n, b| (n << 7) | u32::from(*b)))
}
fn string_end(bytes: &[u8], enc: u8) -> Option<(usize, usize)> {
    if enc == 1 || enc == 2 {
        (0..bytes.len().saturating_sub(1)).step_by(2)
            .find(|&i| bytes[i] == 0 && bytes[i + 1] == 0).map(|i| (i, 2))
    } else {
        bytes.iter().position(|&b| b == 0).map(|i| (i, 1))
    }
}
fn decode(bytes: &[u8], enc: u8, little: &mut bool) -> Option<String> {
    match enc {
        0 => Some(bytes.iter().map(|&b| char::from(b)).collect()),
        3 => Some(std::str::from_utf8(bytes).ok()?.to_owned()),
        1 | 2 => {
            let bytes = if bytes.starts_with(&[0xff, 0xfe]) { *little = true; &bytes[2..] }
                else if bytes.starts_with(&[0xfe, 0xff]) { *little = false; &bytes[2..] }
                else { bytes };
            if bytes.len() % 2 != 0 { return None; }
            let units: Vec<u16> = bytes.chunks_exact(2).map(|b| {
                if *little { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) }
            }).collect();
            String::from_utf16(&units).ok()
        }
        _ => None,
    }
}
fn sylt(bytes: &[u8]) -> Option<Lyrics> {
    // Only millisecond timestamps; MPEG-frame timestamps require stream-specific conversion.
    if bytes.len() < 7 || bytes[0] > 3 || bytes[4] != 2 { return None; }
    let enc = bytes[0];
    let mut little = enc == 1;
    let (desc, sep) = string_end(&bytes[6..], enc)?;
    decode(&bytes[6..6+desc], enc, &mut little)?;
    let mut rest = &bytes[6+desc+sep..];
    let mut lines = Vec::new();
    let mut expanded = 0usize;
    while !rest.is_empty() {
        let (end, sep) = string_end(rest, enc)?;
        let after = end + sep;
        let at = u32::from_be_bytes(rest.get(after..after+4)?.try_into().ok()?);
        let text = decode(&rest[..end], enc, &mut little)?;
        rest = &rest[after+4..];
        let text = text.trim();
        if text.is_empty() { continue; }
        expanded += text.len();
        if text.len() > lyrics::MAX_LINE_BYTES || expanded > lyrics::MAX_EXPANDED_TEXT || lines.len() >= lyrics::MAX_ENTRIES { return None; }
        lines.push(Line { at_ms: u64::from(at), text: text.into() });
    }
    if lines.is_empty() { return None; }
    lines.sort_by_key(|l| l.at_ms);
    Some(Lyrics { lines, synced: true })
}
pub(super) fn read(path: &Path) -> Option<Lyrics> {
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; 10];
    file.read_exact(&mut header).ok()?;
    // Extended headers, tag-level unsync and experimental flags are not interpreted.
    if &header[..3] != b"ID3" || !matches!(header[3], 3 | 4) || header[5] != 0 { return None; }
    let size = u64::from(syncsafe(&header[6..10])?);
    if size > MAX_TAG || size + 10 > file.metadata().ok()?.len() { return None; }
    let end = size + 10;
    while file.stream_position().ok()?.saturating_add(10) <= end {
        let mut frame = [0u8; 10];
        file.read_exact(&mut frame).ok()?;
        if frame[..4].iter().any(|b| !b.is_ascii_uppercase() && !b.is_ascii_digit()) { break; }
        let len = u64::from(if header[3] == 4 { syncsafe(&frame[4..8])? } else { u32::from_be_bytes(frame[4..8].try_into().ok()?) });
        let next = file.stream_position().ok()?.checked_add(len)?;
        if len == 0 || next > end { break; }
        // Ignore compressed, encrypted, grouped and unsynchronized frames.
        if &frame[..4] == b"SYLT" && frame[9] == 0 && len <= lyrics::MAX_BYTES as u64 {
            let mut body = vec![0; len as usize];
            file.read_exact(&mut body).ok()?;
            if let Some(doc) = sylt(&body) { return Some(doc); }
        }
        file.seek(SeekFrom::Start(next)).ok()?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn millisecond_sylt() {
        let mut body = vec![3, b'e', b'n', b'g', 2, 1, 0];
        body.extend_from_slice(b"First line\0");
        body.extend_from_slice(&1000u32.to_be_bytes());
        body.extend_from_slice(b"Second line\0");
        body.extend_from_slice(&2200u32.to_be_bytes());
        let doc = sylt(&body).unwrap();
        assert!(doc.synced);
        assert_eq!(doc.lines[1].at_ms, 2200);
        assert_eq!(&*doc.lines[0].text, "First line");
        assert!(sylt(&body[..body.len()-1]).is_none());
    }
}
