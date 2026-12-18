//! Conservative, deterministic name-only rules. A filename is always inert data.
//! Never open a file or unpack an archive in order to classify it.
use super::{By, Problem, Query, LAB};
use crate::collections::Member;

/// Reserved roots and common secret, system or sensitive item names. This is
/// conservative triage, not a promise to recognize every sensitive document.
pub(super) fn reserved(name: &str) -> bool {
    let s = name.to_lowercase();
    s.is_empty() || s.starts_with(['.','~','$','-']) || s.ends_with([' ','.']) || s.trim()!=s
        || s.chars().any(|c| c.is_control() || matches!(c,'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'))
        || matches!(s.as_str(),"restic"|"snapshots"|"keys"|"locks"|"system volume information"|"node_modules"|"target"|"recovery"|"authorized_keys"|"known_hosts"|"rclone.conf"|"openclaw.json")
        || s.starts_with("rpool-incomplete-") || s.starts_with("id_rsa") || s.starts_with("id_ed25519")
        || ["backup","password","passwd","secret","private_key","private-key","credential","apikey","api_key","api-key","token","keychain","wallet","백업","비밀번호","개인정보","주민등록","인증서","계좌","여권","신분증","제출물"].iter().any(|v|s.contains(v))
        || s.rsplit('.').next().is_some_and(|x|matches!(x,"pem"|"key"|"pfx"|"p12"|"p7b"|"jks"|"der"|"kdbx"|"env"|"age"|"gpg"|"ovpn"|"sqlite"|"sqlite3"|"db"|"part"|"partial"|"crdownload"|"tmp"|"lnk"|"url"|"webloc"|"exe"|"dmg"|"app"|"pkg"|"bat"|"cmd"|"scr"|"ps1"|"sh"|"command"))
}

/// Do not interpret shell patterns, roots, parent traversal or device syntax.
pub(super) fn safe_path(path: &str) -> bool {
    path.len() <= 2048
        && !path.contains([':', '\\'])
        && !path.split('/').any(reserved)
        && crate::mount::namespace::valid_path(path).is_ok()
}

/// A logical drive folder, never a host path. At most one optional leading slash.
fn folder(path: &str) -> Result<String, Problem> {
    let name = path.strip_prefix('/').unwrap_or(path);
    if !safe_path(name) {
        return Err(Problem::Input);
    }
    Ok(name.to_owned())
}

/// Normalize once, with exactly the same contract in the desktop and CLI.
pub(super) fn checked(query: &Query) -> Result<Query, Problem> {
    let mut q = query.clone();
    if (!LAB && (q.move_to.is_some() || q.by == By::Content))
        || (q.by != By::Type && (q.label.is_some() || q.move_to.is_some()))
    {
        return Err(Problem::Input);
    }
    crate::pool::validate_pool_name(&q.pool).map_err(|_| Problem::Input)?;
    q.folder = folder(&q.folder)?;
    if let Some(prefix) = &q.contains {
        if prefix.trim().is_empty()
            || prefix.len() > 160
            || prefix.contains(['/', '\\'])
            || prefix.chars().any(char::is_control)
        {
            return Err(Problem::Input);
        }
        q.contains = Some(prefix.to_lowercase());
    }
    if let Some(value) = &q.extension {
        let ext = value
            .strip_prefix('.')
            .unwrap_or(value)
            .to_ascii_lowercase();
        if ext.is_empty() || ext.len() > 20 || !ext.bytes().all(|v| v.is_ascii_alphanumeric()) {
            return Err(Problem::Input);
        }
        q.extension = Some(ext);
    }
    if let Some(label) = &q.label {
        if q.move_to.is_some()
            || (q.extension.is_none() && q.contains.is_none())
            || reserved(label)
            || label == "★"
        {
            return Err(Problem::Input);
        }
        Member {
            collection: label.clone(),
            revision: "a".repeat(64),
        }
        .validate()
        .map_err(|_| Problem::Input)?;
    }
    if let Some(dest) = &q.move_to {
        let dest = folder(dest)?;
        if dest.to_lowercase() == q.folder.to_lowercase() {
            return Err(Problem::Input);
        }
        q.move_to = Some(dest);
    }
    Ok(q)
}

/// Scope is component-wise. A recursive selection never escapes into a sibling.
pub(super) fn scoped(q: &Query, path: &str) -> bool {
    path.strip_prefix(q.folder.as_str())
        .and_then(|p| p.strip_prefix('/'))
        .is_some_and(|tail| !tail.is_empty() && (q.recursive || !tail.contains('/')))
}

/// Tests the file name only. Filter dimensions are ANDed and never expanded.
pub(super) fn matches(q: &Query, leaf: &str) -> bool {
    q.contains
        .as_ref()
        .is_none_or(|v| leaf.to_lowercase().contains(v))
        && q.extension
            .as_ref()
            .is_none_or(|e| extension(leaf).eq_ignore_ascii_case(e))
}

/// The last extension, excluding dotfiles.
fn extension(leaf: &str) -> &str {
    leaf.rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map_or("", |(_, ext)| ext)
}

/// Cross-device labels remain stable when the GUI language changes. The
/// operator can replace a preset with an explicit scoped classification.
pub(super) fn automatic(leaf: &str) -> Option<&'static str> {
    Some(match extension(leaf).to_ascii_lowercase().as_str() {
        "ppt" | "pptx" | "odp" | "keynote" => "발표자료",
        "pdf" | "docx" | "doc" | "hwp" | "hwpx" | "odt" | "rtf" | "txt" | "md" => "문서",
        "csv" | "xlsx" | "xls" | "ods" | "tsv" | "root" | "parquet" | "hdf5" | "h5" => "데이터",
        "jpg" | "jpeg" | "heic" | "png" | "webp" | "tif" | "tiff" | "gif" | "bmp" => "이미지",
        "mp4" | "mov" | "mkv" | "webm" | "avi" => "영상",
        "wav" | "flac" | "mp3" | "m4a" | "ogg" => "오디오",
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" => "압축파일",
        "jl" | "rs" | "cpp" | "h" | "hpp" | "c" | "py" | "ipynb" => "소스코드",
        _ => return None,
    })
}
