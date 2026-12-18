//! Name allow-list and header checks. Pure functions, no I/O except
//! reading the already pinned file in `verify_stream`.
use super::Kind;
use anyhow::{bail, ensure, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

/// Bytes of the file start kept for format checks.
pub(super) const HEAD: usize = 8192;

pub(super) fn max_size(_kind: Kind) -> u64 {
    8 << 30
}

fn extension(name: &str) -> Option<String> {
    let (_, ext) = name.rsplit_once('.')?;
    Some(ext.to_ascii_lowercase())
}

/// One portable, non-deceptive basename: no path separators, streams, device
/// names, hidden/dot names, control or bidi/zero-width characters.
pub(super) fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && name.len() <= 255 && name.encode_utf16().count() <= 255,
        "unsupported file name length"
    );
    ensure!(
        !name.starts_with(['.', ' ', '-']) && !name.ends_with(['.', ' ']),
        "unsupported file name"
    );
    for c in name.chars() {
        ensure!(
            !c.is_control()
                && !matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*')
                && !matches!(
                    c,
                    '\u{061C}'
                        | '\u{200B}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2060}'..='\u{2064}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{FEFF}'
                ),
            "the file name contains a character that is not allowed"
        );
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|p| {
        stem.strip_prefix(p)
            .is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"))
    });
    ensure!(!reserved, "reserved device file name");
    Ok(())
}

#[derive(Clone, Copy)]
enum Magic {
    Pdf,
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
    Mp3,
    Wav,
    Flac,
    Ogg,
    IsoMedia,
    Matroska,
    Text,
    Ooxml,
    Odf(&'static str),
}

/// Supported document/media extensions. Macro-enabled Office extensions are
/// excluded, but a ZIP header cannot rule out macros or other active content.
fn document_format(ext: &str) -> Option<Magic> {
    Some(match ext {
        "pdf" => Magic::Pdf,
        "png" => Magic::Png,
        "jpg" | "jpeg" => Magic::Jpeg,
        "gif" => Magic::Gif,
        "webp" => Magic::Webp,
        "bmp" => Magic::Bmp,
        "mp3" => Magic::Mp3,
        "wav" => Magic::Wav,
        "flac" => Magic::Flac,
        "ogg" | "oga" | "ogv" | "opus" => Magic::Ogg,
        "mp4" | "m4v" | "m4a" | "mov" => Magic::IsoMedia,
        "webm" | "mkv" | "mka" => Magic::Matroska,
        "txt" | "md" | "log" | "json" => Magic::Text,
        "docx" | "xlsx" | "pptx" => Magic::Ooxml,
        "odt" => Magic::Odf("text"),
        "ods" => Magic::Odf("spreadsheet"),
        "odp" => Magic::Odf("presentation"),
        _ => return None,
    })
}

pub(super) fn classify(name: &str) -> Result<Kind> {
    if !cfg!(any(windows, target_os = "linux", target_os = "macos")) {
        bail!("opening files is unsupported on this platform");
    }
    validate_name(name)?;
    ensure!(
        extension(name).as_deref().and_then(document_format).is_some(),
        "this file type cannot be opened from a snapshot"
    );
    Ok(Kind::Document)
}

/// Check before permissive media tests: ISO media tags start at offset four,
/// and a UTF-16LE BOM can look like an MPEG sync word.
fn blocked_header(head: &[u8]) -> bool {
    const SIGNATURES: &[&[u8]] = &[
        b"MZ",
        b"PE\0\0",
        b"\x7fELF",
        b"#!",
        b"\xFF\xFE",
        b"\xFE\xFF",
        b"\xFE\xED\xFA\xCE",
        b"\xFE\xED\xFA\xCF",
        b"\xCE\xFA\xED\xFE",
        b"\xCF\xFA\xED\xFE",
        b"\xCA\xFE\xBA\xBE",
        b"\xBE\xBA\xFE\xCA",
        b"\xCA\xFE\xBA\xBF",
        b"\xBF\xBA\xFE\xCA",
    ];
    SIGNATURES.iter().any(|s| head.starts_with(s))
}

/// A header match is a consistency check, not a full parse or a safety verdict.
pub(super) fn check_document(name: &str, head: &[u8]) -> Result<()> {
    let ext = extension(name).unwrap_or_default();
    let Some(magic) = document_format(&ext) else {
        bail!("this file type cannot be opened from a snapshot");
    };
    ensure!(!head.is_empty(), "empty file");
    let mut start = head.trim_ascii_start();
    while let Some(rest) = start.strip_prefix(b"\xEF\xBB\xBF") {
        start = rest.trim_ascii_start();
    }
    ensure!(
        !blocked_header(start),
        "the file content does not match its extension; nothing was opened"
    );
    let ok = match magic {
        Magic::Pdf => head.starts_with(b"%PDF-"),
        Magic::Png => head.starts_with(b"\x89PNG\r\n\x1a\n"),
        Magic::Jpeg => head.starts_with(&[0xFF, 0xD8, 0xFF]),
        Magic::Gif => head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a"),
        Magic::Webp => head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP",
        Magic::Bmp => head.len() >= 14 && head.starts_with(b"BM"),
        Magic::Mp3 => {
            head.starts_with(b"ID3")
                || (head.len() >= 2 && head[0] == 0xFF && head[1] & 0xE0 == 0xE0)
        }
        Magic::Wav => head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WAVE",
        Magic::Flac => head.starts_with(b"fLaC"),
        Magic::Ogg => head.starts_with(b"OggS"),
        Magic::IsoMedia => {
            head.len() >= 12
                && matches!(&head[4..8], b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free")
        }
        Magic::Matroska => head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
        Magic::Text => {
            !start.starts_with(b"PK\x03\x04")
                && !start.starts_with(b"[Desktop Entry]")
                && !start.starts_with(b"[InternetShortcut]")
                && head
                    .iter()
                    .all(|b| !matches!(b, 0..=8 | 11 | 14..=26 | 28..=31))
        }
        Magic::Ooxml => zip_first_entry(head).is_some_and(|(entry, _)| {
            [
                "[Content_Types].xml",
                "_rels/.rels",
                "docProps/",
                "word/",
                "xl/",
                "ppt/",
            ]
            .iter()
            .any(|p| entry.starts_with(p.as_bytes()))
        }),
        Magic::Odf(kind) => zip_first_entry(head).is_some_and(|(entry, rest)| {
            entry == b"mimetype"
                && head.len() > 8
                && u16::from_le_bytes([head[8], head[9]]) == 0 // stored
                && rest.starts_with(format!("application/vnd.oasis.opendocument.{kind}").as_bytes())
        }),
    };
    ensure!(
        ok,
        "the file content does not match its extension; nothing was opened"
    );
    Ok(())
}

/// Local header of the first ZIP entry: (name, bytes after name+extra).
fn zip_first_entry(head: &[u8]) -> Option<(&[u8], &[u8])> {
    if head.len() < 30 || !head.starts_with(b"PK\x03\x04") {
        return None;
    }
    let name_len = usize::from(u16::from_le_bytes([head[26], head[27]]));
    let extra_len = usize::from(u16::from_le_bytes([head[28], head[29]]));
    let name = head.get(30..30 + name_len)?;
    let rest = head.get(30 + name_len + extra_len..)?;
    Some((name, rest))
}

/// Re-read the entire file and require the exact size and BLAKE3 hash. Return
/// the first `HEAD` bytes of that same stream for the format check.
pub(super) fn verify_stream(file: &mut File, size: u64, hash: &str) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(0))?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0_u8; 1 << 20];
    let mut head = Vec::with_capacity(HEAD);
    let mut left = size;
    while left != 0 {
        let n = left.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..n])
            .map_err(|_| anyhow::anyhow!("the snapshot is shorter than expected"))?;
        hasher.update(&buffer[..n]);
        if head.len() < HEAD {
            let take = (HEAD - head.len()).min(n);
            head.extend_from_slice(&buffer[..take]);
        }
        left -= n as u64;
    }
    ensure!(
        file.read(&mut [0_u8; 1])? == 0,
        "the snapshot is larger than expected"
    );
    ensure!(
        hasher.finalize().to_hex().as_str() == hash,
        "the snapshot does not match its verified hash; nothing was opened"
    );
    Ok(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_single_safe_basenames() {
        for bad in [
            "",
            ".",
            "..",
            ".hidden.txt",
            "a/b.txt",
            "a\\b.txt",
            "a:b.txt",
            "a.txt.",
            "a.txt ",
            "NUL.txt",
            "com1.txt",
            "-x.txt",
            "a\u{202E}txt.exe",
            "a\0.txt",
            "a\n.txt",
        ] {
            assert!(validate_name(bad).is_err(), "{bad:?}");
        }
        assert!(validate_name("보고서 1.pdf").is_ok());
    }

    #[test]
    fn executable_names_scripts_and_links_have_no_kind() {
        for bad in [
            "tool",
            "a.exe",
            "a.pdf.EXE",
            "a.ELF",
            "a.bin",
            "a.AppImage",
            "a.out",
            "a.desktop",
            "a.lnk",
            "a.bat",
            "a.cmd",
            "a.ps1",
            "a.vbs",
            "a.js",
            "a.jar",
            "a.msi",
            "a.scr",
            "a.com",
            "a.html",
            "a.svg",
            "a.docm",
            "a.zip",
            "a.sh",
            "a.command",
            "a.app",
            "a.dmg",
            "a.url",
            "a.py",
            "a.csv",
            "a.dll",
        ] {
            assert!(classify(bad).is_err(), "{bad}");
        }
        assert_eq!(classify("a.PDF").unwrap(), Kind::Document);
    }

    #[test]
    fn documents_must_match_their_extension() {
        assert!(check_document("a.pdf", b"%PDF-1.7\n").is_ok());
        assert!(check_document("a.pdf", b"MZ\x90\0").is_err());
        assert!(check_document("a.png", b"\x7fELF\x02\x01\x01").is_err());
        assert!(check_document("a.txt", b"hello\n").is_ok());
        assert!(check_document("a.txt", b"#!/bin/sh\n").is_err());
        assert!(check_document("a.txt", b"MZ text").is_err());
        assert!(check_document("a.txt", b"a\0b").is_err());
    }

    #[test]
    fn active_headers_cannot_hide_behind_a_bom_or_a_media_tag() {
        assert!(check_document("notes.md", b"\xEF\xBB\xBF# Notes\n").is_ok());
        for bytes in [
            &b"\xEF\xBB\xBF#!/bin/sh\n"[..],
            b" \r\n\xEF\xBB\xBF \t#!python",
            b"\xEF\xBB\xBFMZ text",
            b"\xFF\xFE#\0!\0",
            b"\x7fELF",
            b"\xCF\xFA\xED\xFE",
            b"\xCA\xFE\xBA\xBF",
            b"[Desktop Entry]\n",
            b"[InternetShortcut]\n",
        ] {
            assert!(check_document("notes.txt", bytes).is_err(), "{bytes:?}");
        }
        assert!(check_document("a.mp4", b"\0\0\0\x18ftypisom").is_ok());
        assert!(check_document("a.mp4", b"\x7fELFftypisom").is_err());
        assert!(check_document("a.mov", b"MZ00moovtest").is_err());
        assert!(check_document("a.mp3", b"\xFF\xFE#\0!\0").is_err());
    }

    #[test]
    fn verification_includes_bytes_beyond_the_first_chunk() -> Result<()> {
        use std::io::Write;

        let mut file = tempfile::tempfile()?;
        let bytes = vec![b'x'; (1 << 20) + 1];
        let size = bytes.len() as u64;
        let hash = blake3::hash(&bytes).to_hex().to_string();
        file.write_all(&bytes)?;
        assert_eq!(verify_stream(&mut file, size, &hash)?, &bytes[..HEAD]);
        file.seek(SeekFrom::End(-1))?;
        file.write_all(b"y")?;
        assert!(verify_stream(&mut file, size, &hash).is_err());
        Ok(())
    }
}
