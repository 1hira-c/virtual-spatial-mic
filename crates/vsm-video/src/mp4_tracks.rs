//! Add the finalized VRChat AAC track to a finalized Media Foundation MP4.
//!
//! This is deliberately not a general MP4 editor: inputs must be local,
//! non-fragmented files (one video + microphone, and one audio-only sidecar).
//! Encoded media is copied verbatim with a fixed-size buffer. Only bounded
//! `moov` metadata is held in memory. Callers replace their primary only after
//! this function succeeds; neither input is ever opened for writing.

use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const MAX_METADATA: u64 = 64 * 1024 * 1024;
const MAX_BOXES: usize = 65_536;
const COPY_BUFFER: usize = 1024 * 1024;

#[cfg(windows)]
fn windows_publication_path(path: &Path) -> Result<PathBuf> {
    let name = path.file_name().context("Missing publication file name")?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    // canonicalize uses Rust's Windows long-path handling and produces an
    // absolute verbatim path (including UNC). Resolve only the existing parent:
    // the destination need not exist, and the final entry must not be followed.
    Ok(fs::canonicalize(parent)
        .context("Cannot resolve publication directory")?
        .join(name))
}

/// Publish a completed file on the same volume without replacing any existing
/// destination. Windows' std::fs::rename permits replacement, so use the native
/// no-replace move rather than a racy exists-check followed by rename.
pub fn publish_complete(source: &Path, destination: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileExW(source: *const u16, destination: *const u16, flags: u32) -> i32;
        }
        let source: Vec<_> = windows_publication_path(source)?
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        let destination: Vec<_> = windows_publication_path(destination)?
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        ensure!(
            !source[..source.len() - 1].contains(&0)
                && !destination[..destination.len() - 1].contains(&0),
            "Invalid publication path"
        );
        // MOVEFILE_WRITE_THROUGH; deliberately omit MOVEFILE_REPLACE_EXISTING.
        if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 8) } == 0 {
            return Err(std::io::Error::last_os_error()).context("Cannot publish completed file");
        }
    }
    #[cfg(not(windows))]
    {
        fs::hard_link(source, destination).context("Cannot publish completed file")?;
        // Publication has succeeded even if an extra source link cannot be removed.
        let _ = fs::remove_file(source);
    }
    Ok(())
}

struct PendingOutput {
    path: PathBuf,
    file: Option<File>,
}
impl PendingOutput {
    fn create(destination: &Path) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        ensure!(!destination.exists(), "MP4 output already exists");
        let parent = destination
            .parent()
            .context("Missing MP4 output directory")?;
        for _ in 0..100 {
            let path = parent.join(format!(
                ".vsm-mp4-{}-{}.partial",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file: Some(file),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error).context("Cannot create temporary MP4 output"),
            }
        }
        bail!("Cannot allocate a unique temporary MP4 output")
    }
    fn publish(&mut self, destination: &Path) -> Result<()> {
        self.file.take();
        publish_complete(&self.path, destination)
    }
}
impl Drop for PendingOutput {
    fn drop(&mut self) {
        self.file.take();
        // Only the unique file created by this instance is eligible for cleanup.
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Clone, Copy, Debug)]
struct DiskBox {
    kind: [u8; 4],
    start: u64,
    size: u64,
    header: u64,
    unbounded: bool,
}
impl DiskBox {
    fn payload_start(self) -> u64 {
        self.start + self.header
    }
    fn end(self) -> u64 {
        self.start + self.size
    }
}

#[derive(Clone, Copy)]
struct Atom<'a> {
    kind: [u8; 4],
    raw: &'a [u8],
    body: &'a [u8],
}

#[derive(Clone, Copy)]
struct MediaRange {
    source: u64,
    end: u64,
    destination: u64,
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(
        bytes
            .get(at..at + 4)
            .context("Truncated MP4 integer")?
            .try_into()?,
    ))
}
fn u64_at(bytes: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_be_bytes(
        bytes
            .get(at..at + 8)
            .context("Truncated MP4 integer")?
            .try_into()?,
    ))
}
fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}
fn put_u64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_be_bytes());
}

fn read_header(reader: &mut (impl Read + Seek), start: u64, end: u64) -> Result<DiskBox> {
    ensure!(end.saturating_sub(start) >= 8, "Truncated MP4 box header");
    reader.seek(SeekFrom::Start(start))?;
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes)?;
    let short = u32::from_be_bytes(bytes[..4].try_into()?);
    let kind = bytes[4..8].try_into()?;
    let (size, header) = if short == 1 {
        ensure!(end - start >= 16, "Truncated extended MP4 box header");
        reader.read_exact(&mut bytes)?;
        (u64::from_be_bytes(bytes), 16)
    } else if short == 0 {
        (end - start, 8)
    } else {
        (u64::from(short), 8)
    };
    ensure!(
        size >= header && size <= end - start,
        "Invalid MP4 box size"
    );
    Ok(DiskBox {
        kind,
        start,
        size,
        header,
        unbounded: short == 0,
    })
}

fn scan(file: &mut File) -> Result<Vec<DiskBox>> {
    let end = file.metadata()?.len();
    let mut boxes = Vec::new();
    let mut start = 0;
    while start < end {
        ensure!(boxes.len() < MAX_BOXES, "Too many MP4 boxes");
        let atom = read_header(file, start, end)?;
        ensure!(
            !matches!(&atom.kind, b"moof" | b"mfra" | b"sidx" | b"ssix" | b"styp"),
            "Fragmented/indexed MP4 is not supported for audio-track addition"
        );
        ensure!(
            !atom.unbounded || atom.kind == *b"moov" || atom.size <= u32::MAX as u64,
            "Unbounded MP4 box above 4 GiB is not a finalized Media Foundation file"
        );
        start = atom.end();
        boxes.push(atom);
    }
    ensure!(
        boxes.iter().filter(|b| b.kind == *b"ftyp").count() == 1,
        "Missing or repeated MP4 file type"
    );
    ensure!(
        boxes.iter().filter(|b| b.kind == *b"moov").count() == 1,
        "Missing or repeated MP4 movie metadata"
    );
    ensure!(
        boxes
            .iter()
            .any(|b| b.kind == *b"mdat" && b.size > b.header),
        "Missing MP4 media data"
    );
    Ok(boxes)
}

fn atoms(mut bytes: &[u8]) -> Result<Vec<Atom<'_>>> {
    let mut result = Vec::new();
    while !bytes.is_empty() {
        ensure!(result.len() < MAX_BOXES, "Too many MP4 metadata boxes");
        let short = u32_at(bytes, 0)?;
        let kind = bytes
            .get(4..8)
            .context("Truncated MP4 box type")?
            .try_into()?;
        // A zero-sized child could swallow a subsequently appended track.
        ensure!(short != 0, "Unbounded MP4 metadata box is unsupported");
        let (size, header) = if short == 1 {
            (u64_at(bytes, 8)?, 16)
        } else {
            (u64::from(short), 8)
        };
        ensure!(
            size >= header && size <= bytes.len() as u64,
            "Invalid MP4 metadata size"
        );
        let size = usize::try_from(size)?;
        result.push(Atom {
            kind,
            raw: &bytes[..size],
            body: &bytes[header as usize..size],
        });
        bytes = &bytes[size..];
    }
    Ok(result)
}

fn one<'a>(children: &[Atom<'a>], kind: &[u8; 4]) -> Result<Atom<'a>> {
    let mut matches = children.iter().filter(|b| b.kind == *kind);
    let result = *matches
        .next()
        .with_context(|| format!("Missing MP4 {} box", String::from_utf8_lossy(kind)))?;
    ensure!(matches.next().is_none(), "Duplicate MP4 metadata box");
    Ok(result)
}

fn boxed(kind: &[u8; 4], body: &[u8]) -> Result<Vec<u8>> {
    let size = body
        .len()
        .checked_add(8)
        .context("MP4 metadata size overflow")?;
    ensure!(
        size as u64 <= MAX_METADATA,
        "MP4 metadata exceeds 64 MiB limit"
    );
    let mut bytes = Vec::with_capacity(size);
    bytes.extend(u32::try_from(size)?.to_be_bytes());
    bytes.extend(kind);
    bytes.extend(body);
    Ok(bytes)
}

fn append(body: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    ensure!(
        body.len()
            .checked_add(bytes.len())
            .is_some_and(|n| n as u64 + 8 <= MAX_METADATA),
        "MP4 metadata exceeds 64 MiB limit"
    );
    body.extend(bytes);
    Ok(())
}

fn movie(file: &mut File, boxes: &[DiskBox]) -> Result<Vec<u8>> {
    let atom = *boxes.iter().find(|b| b.kind == *b"moov").unwrap();
    let size = atom.size - atom.header;
    ensure!(size <= MAX_METADATA, "MP4 metadata exceeds 64 MiB limit");
    let mut bytes = vec![0; usize::try_from(size)?];
    file.seek(SeekFrom::Start(atom.payload_start()))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn full_version(body: &[u8]) -> Result<u8> {
    let version = *body.first().context("Truncated MP4 full box")?;
    ensure!(version <= 1, "Unsupported MP4 metadata version");
    Ok(version)
}

fn movie_time(body: &[u8]) -> Result<(u32, u64)> {
    let version = full_version(body)?;
    let (scale_at, duration_at) = if version == 0 { (12, 16) } else { (20, 24) };
    let scale = u32_at(body, scale_at)?;
    let duration = if version == 0 {
        u64::from(u32_at(body, duration_at)?)
    } else {
        u64_at(body, duration_at)?
    };
    ensure!(
        scale != 0
            && duration
                != if version == 0 {
                    u32::MAX as u64
                } else {
                    u64::MAX
                },
        "Unfinalized or invalid MP4 duration/timescale"
    );
    Ok((scale, duration))
}

fn scaled(value: u64, source: u32, destination: u32) -> Result<u64> {
    ensure!(
        source != 0 && destination != 0,
        "Invalid MP4 movie timescale"
    );
    // Round cumulative boundaries upward, avoiding per-edit accumulated error.
    u64::try_from((u128::from(value) * u128::from(destination)).div_ceil(u128::from(source)))
        .context("MP4 duration overflow")
}

fn track_header(atom: Atom<'_>) -> Result<(u32, u64)> {
    let version = full_version(atom.body)?;
    ensure!(
        atom.body.len() >= if version == 0 { 84 } else { 96 },
        "Truncated MP4 track header"
    );
    let (id_at, duration_at) = if version == 0 { (12, 20) } else { (20, 28) };
    let id = u32_at(atom.body, id_at)?;
    let duration = if version == 0 {
        u64::from(u32_at(atom.body, duration_at)?)
    } else {
        u64_at(atom.body, duration_at)?
    };
    ensure!(
        id != 0
            && duration
                != if version == 0 {
                    u32::MAX as u64
                } else {
                    u64::MAX
                },
        "Unfinalized or invalid MP4 track header"
    );
    Ok((id, duration))
}

fn patch_track_header(atom: Atom<'_>, id: u32, duration: u64, group: u16) -> Result<Vec<u8>> {
    track_header(atom)?;
    let mut body = atom.body.to_vec();
    if body[0] == 0 && duration > u32::MAX as u64 {
        let old = body;
        body = vec![1, old[1], old[2], old[3]];
        body.extend(u64::from(u32_at(&old, 4)?).to_be_bytes());
        body.extend(u64::from(u32_at(&old, 8)?).to_be_bytes());
        body.extend(&old[12..20]); // track ID and reserved field
        body.extend(duration.to_be_bytes());
        body.extend(&old[24..]);
    }
    if body[0] == 0 {
        put_u32(&mut body, 12, id);
        put_u32(&mut body, 20, u32::try_from(duration)?);
    } else {
        put_u32(&mut body, 20, id);
        put_u64(&mut body, 28, duration);
    }
    let group_at = if body[0] == 0 { 34 } else { 46 };
    body[group_at..group_at + 2].copy_from_slice(&group.to_be_bytes());
    boxed(b"tkhd", &body)
}

fn patch_movie_header(atom: Atom<'_>, duration: u64, next_id: u32) -> Result<Vec<u8>> {
    let version = full_version(atom.body)?;
    ensure!(
        atom.body.len() >= if version == 0 { 100 } else { 112 },
        "Truncated MP4 movie header"
    );
    let mut body = atom.body.to_vec();
    if version == 0 && duration > u32::MAX as u64 {
        let old = body;
        body = vec![1, old[1], old[2], old[3]];
        body.extend(u64::from(u32_at(&old, 4)?).to_be_bytes());
        body.extend(u64::from(u32_at(&old, 8)?).to_be_bytes());
        body.extend(&old[12..16]);
        body.extend(duration.to_be_bytes());
        body.extend(&old[20..]);
    }
    if body[0] == 0 {
        put_u32(&mut body, 16, u32::try_from(duration)?);
        put_u32(&mut body, 96, next_id);
    } else {
        put_u64(&mut body, 24, duration);
        put_u32(&mut body, 108, next_id);
    }
    boxed(b"mvhd", &body)
}

fn handler(track: Atom<'_>) -> Result<[u8; 4]> {
    let children = atoms(track.body)?;
    let media = atoms(one(&children, b"mdia")?.body)?;
    let header = one(&media, b"hdlr")?;
    Ok(header
        .body
        .get(8..12)
        .context("Truncated MP4 handler")?
        .try_into()?)
}

fn sample_table(track: Atom<'_>) -> Result<Atom<'_>> {
    let track = atoms(track.body)?;
    let media = atoms(one(&track, b"mdia")?.body)?;
    movie_time(one(&media, b"mdhd")?.body)?;
    let info = atoms(one(&media, b"minf")?.body)?;
    let data = atoms(one(&info, b"dinf")?.body)?;
    let references = one(&data, b"dref")?;
    ensure!(
        u32_at(references.body, 4)? == 1,
        "External/multiple MP4 data references are unsupported"
    );
    let entries = atoms(
        references
            .body
            .get(8..)
            .context("Truncated MP4 data reference")?,
    )?;
    ensure!(
        entries.len() == 1 && entries[0].kind == *b"url " && u32_at(entries[0].body, 0)? == 1,
        "External MP4 data references are unsupported"
    );
    let table = one(&info, b"stbl")?;
    let samples = atoms(table.body)?;
    ensure!(
        !samples.iter().any(|b| matches!(&b.kind, b"saio" | b"senc")),
        "Encrypted MP4 audio is unsupported"
    );
    let description = one(&samples, b"stsd")?;
    let descriptions = atoms(
        description
            .body
            .get(8..)
            .context("Truncated MP4 sample description")?,
    )?;
    ensure!(
        u32_at(description.body, 4)? == descriptions.len() as u32 && !descriptions.is_empty(),
        "Invalid MP4 sample descriptions"
    );
    for entry in &descriptions {
        ensure!(
            entry.body.get(6..8) == Some(&[0, 1]),
            "External MP4 sample reference is unsupported"
        );
    }
    if handler_from_media(&media)? == *b"soun" {
        ensure!(
            descriptions.iter().all(|b| b.kind == *b"mp4a"),
            "Expected Media Foundation AAC audio"
        );
    }
    Ok(table)
}

fn handler_from_media(media: &[Atom<'_>]) -> Result<[u8; 4]> {
    Ok(one(media, b"hdlr")?
        .body
        .get(8..12)
        .context("Truncated MP4 handler")?
        .try_into()?)
}

fn chunk_table(table: Atom<'_>) -> Result<Atom<'_>> {
    let children = atoms(table.body)?;
    let mut tables = children
        .iter()
        .filter(|b| matches!(&b.kind, b"stco" | b"co64"));
    let offsets = *tables.next().context("Missing MP4 chunk offsets")?;
    ensure!(tables.next().is_none(), "Duplicate MP4 chunk offset tables");
    Ok(offsets)
}

fn patch_offsets(atom: Atom<'_>, ranges: &[MediaRange]) -> Result<Vec<u8>> {
    ensure!(
        atom.body.first() == Some(&0),
        "Unsupported MP4 chunk-offset version"
    );
    let count = u32_at(atom.body, 4)? as usize;
    let width = if atom.kind == *b"stco" { 4 } else { 8 };
    ensure!(
        count != 0
            && 8usize.checked_add(
                count
                    .checked_mul(width)
                    .context("MP4 chunk count overflow")?
            ) == Some(atom.body.len()),
        "Invalid or empty MP4 chunk offset table"
    );
    let mut body = Vec::new();
    append(&mut body, &atom.body[..8])?;
    for index in 0..count {
        let old = if width == 4 {
            u64::from(u32_at(atom.body, 8 + index * width)?)
        } else {
            u64_at(atom.body, 8 + index * width)?
        };
        let range = ranges
            .iter()
            .find(|r| old >= r.source && old < r.end)
            .context("MP4 chunk points outside media data")?;
        let new = range
            .destination
            .checked_add(old - range.source)
            .context("MP4 chunk offset overflow")?;
        append(&mut body, &new.to_be_bytes())?;
    }
    boxed(b"co64", &body)
}

fn patch_edits(atom: Atom<'_>, source: u32, destination: u32) -> Result<(Vec<u8>, u64)> {
    let children = atoms(atom.body)?;
    let edit = one(&children, b"elst")?;
    let version = full_version(edit.body)?;
    let count = u32_at(edit.body, 4)? as usize;
    let width = if version == 0 { 12 } else { 20 };
    ensure!(
        8usize.checked_add(
            count
                .checked_mul(width)
                .context("MP4 edit count overflow")?
        ) == Some(edit.body.len()),
        "Invalid MP4 edit list"
    );
    let mut edits = vec![1, edit.body[1], edit.body[2], edit.body[3]];
    append(&mut edits, &u32::try_from(count)?.to_be_bytes())?;
    let mut source_end = 0u64;
    let mut converted_end = 0;
    for index in 0..count {
        let at = 8 + index * width;
        let duration = if version == 0 {
            u64::from(u32_at(edit.body, at)?)
        } else {
            u64_at(edit.body, at)?
        };
        source_end = source_end
            .checked_add(duration)
            .context("MP4 edit duration overflow")?;
        let end = scaled(source_end, source, destination)?;
        ensure!(
            duration == 0 || end > converted_end,
            "MP4 edit is shorter than the destination movie timescale can represent"
        );
        append(&mut edits, &(end - converted_end).to_be_bytes())?;
        converted_end = end;
        let media_time = if version == 0 {
            i64::from(i32::from_be_bytes(edit.body[at + 4..at + 8].try_into()?))
        } else {
            i64::from_be_bytes(edit.body[at + 8..at + 16].try_into()?)
        };
        append(&mut edits, &media_time.to_be_bytes())?;
        append(&mut edits, &edit.body[at + width - 4..at + width])?;
    }
    let mut body = Vec::new();
    for child in children {
        if child.kind == *b"elst" {
            append(&mut body, &boxed(b"elst", &edits)?)?;
        } else {
            append(&mut body, child.raw)?;
        }
    }
    Ok((boxed(b"edts", &body)?, converted_end))
}

fn patch_media(atom: Atom<'_>, ranges: Option<&[MediaRange]>, label: &str) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    for child in atoms(atom.body)? {
        match &child.kind {
            b"hdlr" => {
                ensure!(child.body.len() >= 24, "Truncated MP4 handler");
                let mut handler = child.body[..24].to_vec();
                handler.extend(label.as_bytes());
                handler.push(0);
                append(&mut body, &boxed(b"hdlr", &handler)?)?;
            }
            b"minf" if ranges.is_some() => {
                let mut info = Vec::new();
                for item in atoms(child.body)? {
                    if item.kind == *b"stbl" {
                        let mut table = Vec::new();
                        for entry in atoms(item.body)? {
                            if matches!(&entry.kind, b"stco" | b"co64") {
                                append(&mut table, &patch_offsets(entry, ranges.unwrap())?)?;
                            } else {
                                append(&mut table, entry.raw)?;
                            }
                        }
                        append(&mut info, &boxed(b"stbl", &table)?)?;
                    } else {
                        append(&mut info, item.raw)?;
                    }
                }
                append(&mut body, &boxed(b"minf", &info)?)?;
            }
            _ => append(&mut body, child.raw)?,
        }
    }
    boxed(b"mdia", &body)
}

fn patch_audio(
    track: Atom<'_>,
    id: u32,
    source: u32,
    destination: u32,
    ranges: Option<&[MediaRange]>,
    group: u16,
    label: &str,
) -> Result<(Vec<u8>, u64)> {
    let children = atoms(track.body)?;
    ensure!(
        ranges.is_none() || !children.iter().any(|b| b.kind == *b"tref"),
        "Referenced sidecar tracks are unsupported"
    );
    let (_, duration) = track_header(one(&children, b"tkhd")?)?;
    let mut duration = scaled(duration, source, destination)?;
    let mut edits = None;
    if ranges.is_some() {
        for child in &children {
            if child.kind == *b"edts" {
                ensure!(edits.is_none(), "Duplicate MP4 track edits");
                let (converted, end) = patch_edits(*child, source, destination)?;
                duration = duration.max(end);
                edits = Some(converted);
            }
        }
    }
    let mut body = Vec::new();
    for child in children {
        match &child.kind {
            b"tkhd" => {
                let mut header = patch_track_header(child, id, duration, group)?;
                let flags = u32_at(&header, 8)?;
                // Keep the microphone as the default presentation. The game
                // track remains a selectable alternate, not a mixed third track.
                put_u32(
                    &mut header,
                    8,
                    if ranges.is_some() {
                        flags & !1
                    } else {
                        flags | 1
                    },
                );
                append(&mut body, &header)?;
            }
            b"edts" if edits.is_some() => append(&mut body, edits.as_ref().unwrap())?,
            b"mdia" => append(&mut body, &patch_media(child, ranges, label)?)?,
            _ => append(&mut body, child.raw)?,
        }
    }
    Ok((boxed(b"trak", &body)?, duration))
}

fn identity_ranges(boxes: &[DiskBox]) -> Vec<MediaRange> {
    boxes
        .iter()
        .filter(|b| b.kind == *b"mdat")
        .map(|b| MediaRange {
            source: b.payload_start(),
            end: b.end(),
            destination: b.payload_start(),
        })
        .collect()
}

fn appended_ranges(boxes: &[DiskBox], mut at: u64) -> Result<Vec<MediaRange>> {
    let mut ranges = Vec::new();
    for atom in boxes
        .iter()
        .filter(|b| !matches!(&b.kind, b"ftyp" | b"moov"))
    {
        let size = if atom.kind == *b"mdat" {
            ranges.push(MediaRange {
                source: atom.payload_start(),
                end: atom.end(),
                destination: at.checked_add(16).context("MP4 file offset overflow")?,
            });
            (atom.size - atom.header)
                .checked_add(16)
                .context("MP4 file size overflow")?
        } else {
            atom.size
        };
        at = at.checked_add(size).context("MP4 file size overflow")?;
    }
    Ok(ranges)
}

fn combined_movie(
    primary: &[u8],
    game: &[u8],
    primary_ranges: &[MediaRange],
    game_ranges: &[MediaRange],
) -> Result<Vec<u8>> {
    let children = atoms(primary)?;
    let additional = atoms(game)?;
    ensure!(
        !children
            .iter()
            .chain(&additional)
            .any(|b| matches!(&b.kind, b"mvex" | b"cmov")),
        "Fragmented/compressed MP4 metadata is unsupported"
    );
    let header = one(&children, b"mvhd")?;
    let (timescale, mut duration) = movie_time(header.body)?;
    let (other_scale, _) = movie_time(one(&additional, b"mvhd")?.body)?;
    let primary_tracks: Vec<_> = children
        .iter()
        .filter(|b| b.kind == *b"trak")
        .copied()
        .collect();
    let game_tracks: Vec<_> = additional
        .iter()
        .filter(|b| b.kind == *b"trak")
        .copied()
        .collect();
    ensure!(
        primary_tracks.len() == 2 && game_tracks.len() == 1,
        "Expected video+microphone MP4 and one audio-only sidecar"
    );
    let mut ids = HashSet::new();
    let mut video_count = 0;
    let mut audio_count = 0;
    let mut group = 1u16;
    for track in &primary_tracks {
        let track_children = atoms(track.body)?;
        let tkhd = one(&track_children, b"tkhd")?;
        let (id, end) = track_header(tkhd)?;
        ensure!(ids.insert(id), "Duplicate MP4 track ID");
        duration = duration.max(end);
        match &handler(*track)? {
            b"vide" => video_count += 1,
            b"soun" => audio_count += 1,
            _ => bail!("Unsupported primary MP4 track type"),
        }
        let offset = if tkhd.body[0] == 0 { 34 } else { 46 };
        let alternate = u16::from_be_bytes(tkhd.body[offset..offset + 2].try_into()?);
        group = group.max(
            alternate
                .checked_add(1)
                .context("MP4 alternate track groups exhausted")?,
        );
        // Validate existing local offsets even though the prefix is unchanged.
        patch_offsets(chunk_table(sample_table(*track)?)?, primary_ranges)?;
    }
    ensure!(
        video_count == 1 && audio_count == 1 && handler(game_tracks[0])? == *b"soun",
        "Expected H.264 video and two AAC audio tracks"
    );
    chunk_table(sample_table(game_tracks[0])?)?;
    let next_at = if header.body[0] == 0 { 96 } else { 108 };
    let new_id = ids
        .iter()
        .max()
        .copied()
        .unwrap()
        .checked_add(1)
        .context("MP4 track IDs exhausted")?
        .max(u32_at(header.body, next_at)?);
    let next_id = new_id.checked_add(1).context("MP4 track IDs exhausted")?;
    let (game_track, game_duration) = patch_audio(
        game_tracks[0],
        new_id,
        other_scale,
        timescale,
        Some(game_ranges),
        group,
        "VRChat audio",
    )?;
    duration = duration.max(game_duration);
    let mut movie = Vec::new();
    for child in children {
        if child.kind == *b"mvhd" {
            append(&mut movie, &patch_movie_header(child, duration, next_id)?)?;
        } else if child.kind == *b"trak" && handler(child)? == *b"soun" {
            let (id, _) = track_header(one(&atoms(child.body)?, b"tkhd")?)?;
            append(
                &mut movie,
                &patch_audio(
                    child,
                    id,
                    timescale,
                    timescale,
                    None,
                    group,
                    "VSM microphone",
                )?
                .0,
            )?;
        } else {
            append(&mut movie, child.raw)?;
        }
    }
    append(&mut movie, &game_track)?;
    boxed(b"moov", &movie)
}

fn copy_range(
    reader: &mut (impl Read + Seek),
    writer: &mut impl Write,
    start: u64,
    mut bytes: u64,
    buffer: &mut [u8],
) -> Result<()> {
    reader.seek(SeekFrom::Start(start))?;
    while bytes != 0 {
        let count = bytes.min(buffer.len() as u64) as usize;
        reader.read_exact(&mut buffer[..count])?;
        writer.write_all(&buffer[..count])?;
        bytes -= count as u64;
    }
    Ok(())
}

fn write_original(
    file: &mut File,
    atom: DiskBox,
    output: &mut impl Write,
    buffer: &mut [u8],
    hide_movie: bool,
) -> Result<()> {
    if hide_movie || atom.unbounded {
        if atom.header == 16 {
            output.write_all(&1u32.to_be_bytes())?;
            output.write_all(if hide_movie { b"free" } else { &atom.kind })?;
            output.write_all(&atom.size.to_be_bytes())?;
        } else {
            output.write_all(&u32::try_from(atom.size)?.to_be_bytes())?;
            output.write_all(if hide_movie { b"free" } else { &atom.kind })?;
        }
        copy_range(
            file,
            output,
            atom.payload_start(),
            atom.size - atom.header,
            buffer,
        )
    } else {
        copy_range(file, output, atom.start, atom.size, buffer)
    }
}

/// Produce a new MP4 with video, processed microphone, and VRChat audio tracks.
/// No media sample is decoded or re-encoded. Existing output paths are refused.
/// On failure both finalized source files remain intact; only our partial output
/// is removed. Success does not delete sources or replace the caller's primary.
pub fn add_audio_track(primary: &Path, game_audio: &Path, destination: &Path) -> Result<()> {
    add_audio_track_with(primary, game_audio, destination, || Ok(()))
}

fn add_audio_track_with(
    primary: &Path,
    game_audio: &Path,
    destination: &Path,
    before_publish: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let mut main = File::open(primary).context("Cannot open video/microphone MP4")?;
    let mut game = File::open(game_audio).context("Cannot open VRChat audio sidecar")?;
    let main_boxes = scan(&mut main)?;
    let game_boxes = scan(&mut game)?;
    let main_metadata = movie(&mut main, &main_boxes)?;
    let game_metadata = movie(&mut game, &game_boxes)?;
    ensure!(
        (main_metadata.len() as u64)
            .checked_add(game_metadata.len() as u64)
            .is_some_and(|n| n <= MAX_METADATA),
        "Combined MP4 metadata exceeds 64 MiB limit"
    );
    let ranges = appended_ranges(
        &game_boxes,
        main_boxes.last().context("Empty primary MP4")?.end(),
    )?;
    let metadata = combined_movie(
        &main_metadata,
        &game_metadata,
        &identity_ranges(&main_boxes),
        &ranges,
    )?;
    let mut pending = PendingOutput::create(destination)?;
    let result = (|| -> Result<()> {
        let output = pending.file.as_mut().unwrap();
        let mut buffer = vec![0; COPY_BUFFER];
        for atom in main_boxes {
            write_original(
                &mut main,
                atom,
                &mut *output,
                &mut buffer,
                atom.kind == *b"moov",
            )?;
        }
        for atom in game_boxes
            .iter()
            .filter(|b| !matches!(&b.kind, b"ftyp" | b"moov"))
        {
            if atom.kind == *b"mdat" {
                output.write_all(&1u32.to_be_bytes())?;
                output.write_all(b"mdat")?;
                output.write_all(&(atom.size - atom.header + 16).to_be_bytes())?;
                copy_range(
                    &mut game,
                    &mut *output,
                    atom.payload_start(),
                    atom.size - atom.header,
                    &mut buffer,
                )?;
            } else {
                write_original(&mut game, *atom, &mut *output, &mut buffer, false)?;
            }
        }
        output.write_all(&metadata)?;
        output.sync_all()?;
        before_publish()?;
        pending.publish(destination)
    })();
    result.context("Adding the VRChat audio track failed; both source files were retained")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{self, Cursor},
        time::{SystemTime, UNIX_EPOCH},
    };

    struct TestRoot(std::path::PathBuf);
    impl TestRoot {
        fn new() -> Result<Self> {
            Self::in_directory(&std::env::temp_dir())
        }
        fn in_directory(parent: &Path) -> Result<Self> {
            let path = parent.join(format!(
                "vsm-mp4-tracks-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }
    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    // Structural fixtures only: native tests supply real H.264/AAC samples.
    fn header(scale: u32, duration: u32, next_id: u32) -> Result<Vec<u8>> {
        let mut body = vec![0; 100];
        put_u32(&mut body, 12, scale);
        put_u32(&mut body, 16, duration);
        put_u32(&mut body, 96, next_id);
        boxed(b"mvhd", &body)
    }
    fn track(
        id: u32,
        kind: &[u8; 4],
        scale: u32,
        duration: u32,
        offsets: &[u64],
        wide: bool,
        edits: Option<&[(u32, i32)]>,
    ) -> Result<Vec<u8>> {
        let mut tkhd = vec![0; 84];
        tkhd[3] = 3;
        put_u32(&mut tkhd, 12, id);
        put_u32(&mut tkhd, 20, duration);
        let mut mdhd = vec![0; 24];
        put_u32(&mut mdhd, 12, scale);
        put_u32(&mut mdhd, 16, duration);
        let mut hdlr = vec![0; 24];
        hdlr[8..12].copy_from_slice(kind);
        hdlr.extend(b"original\0");
        let url = boxed(b"url ", &[0, 0, 0, 1])?;
        let mut dref = vec![0, 0, 0, 0, 0, 0, 0, 1];
        dref.extend(url);
        let dinf = boxed(b"dinf", &boxed(b"dref", &dref)?)?;
        let mut entry = vec![0; 8];
        entry[7] = 1;
        let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stsd.extend(boxed(
            if kind == b"soun" { b"mp4a" } else { b"avc1" },
            &entry,
        )?);
        let mut chunks = vec![0; 4];
        chunks.extend(u32::try_from(offsets.len())?.to_be_bytes());
        for offset in offsets {
            if wide {
                chunks.extend(offset.to_be_bytes());
            } else {
                chunks.extend(u32::try_from(*offset)?.to_be_bytes());
            }
        }
        let mut stbl = boxed(b"stsd", &stsd)?;
        stbl.extend(boxed(if wide { b"co64" } else { b"stco" }, &chunks)?);
        stbl.extend(boxed(b"zzzz", b"unknown sample-table bytes")?);
        let mut minf = dinf;
        minf.extend(boxed(b"stbl", &stbl)?);
        let mut mdia = boxed(b"mdhd", &mdhd)?;
        mdia.extend(boxed(b"hdlr", &hdlr)?);
        mdia.extend(boxed(b"minf", &minf)?);
        let mut trak = boxed(b"tkhd", &tkhd)?;
        if let Some(entries) = edits {
            let mut elst = vec![0; 4];
            elst.extend(u32::try_from(entries.len())?.to_be_bytes());
            for (length, media_time) in entries {
                elst.extend(length.to_be_bytes());
                elst.extend(media_time.to_be_bytes());
                elst.extend([0, 1, 0, 0]);
            }
            trak.extend(boxed(b"edts", &boxed(b"elst", &elst)?)?);
        }
        trak.extend(boxed(b"mdia", &mdia)?);
        trak.extend(boxed(b"uuid", b"opaque track metadata")?);
        boxed(b"trak", &trak)
    }

    fn fixture(path: &Path, primary: bool, front_movie: bool) -> Result<Vec<u8>> {
        let ftyp = boxed(b"ftyp", b"isom\0\0\0\0isommp42")?;
        let payload = if primary {
            b"VIDEO+MIC-AAC".as_slice()
        } else {
            b"VRCHAT-AAC-DATA".as_slice()
        };
        let mdat = boxed(b"mdat", payload)?;
        let make_movie = |offset| -> Result<Vec<u8>> {
            let mut movie = header(
                if primary { 1000 } else { 48000 },
                if primary { 1800 } else { 96000 },
                if primary { 3 } else { 2 },
            )?;
            if primary {
                movie.extend(track(1, b"vide", 1000, 1800, &[offset], false, None)?);
                movie.extend(track(2, b"soun", 1000, 1800, &[offset + 1], true, None)?);
            } else {
                movie.extend(track(
                    1,
                    b"soun",
                    48000,
                    96000,
                    &[offset, offset + 2],
                    false,
                    Some(&[(4800, -1), (91200, 1024)]),
                )?);
            }
            movie.extend(boxed(b"zzzz", b"opaque movie metadata")?);
            boxed(b"moov", &movie)
        };
        let offset = ftyp.len() as u64
            + 8
            + if front_movie {
                make_movie(0)?.len() as u64
            } else {
                0
            };
        let moov = make_movie(offset)?;
        let mut bytes = ftyp;
        if front_movie {
            bytes.extend(moov);
            bytes.extend(mdat);
        } else {
            bytes.extend(mdat);
            bytes.extend(moov);
        }
        bytes.extend(boxed(b"uuid", b"opaque top-level metadata")?);
        fs::write(path, &bytes)?;
        Ok(bytes)
    }

    #[test]
    fn combines_tracks_without_changing_samples_and_preserves_opaque_boxes() -> Result<()> {
        for front in [false, true] {
            let root = TestRoot::new()?;
            let primary = root.0.join("main.mp4");
            let game = root.0.join("game.m4a");
            let output = root.0.join("combined.mp4");
            let before_main = fixture(&primary, true, front)?;
            let before_game = fixture(&game, false, !front)?;
            add_audio_track(&primary, &game, &output)?;
            assert_eq!(fs::read(&primary)?, before_main);
            assert_eq!(fs::read(&game)?, before_game);
            let mut file = File::open(&output)?;
            let layout = scan(&mut file)?;
            assert_eq!(layout.iter().filter(|b| b.kind == *b"moov").count(), 1);
            assert_eq!(layout.iter().filter(|b| b.kind == *b"mdat").count(), 2);
            assert_eq!(layout.iter().filter(|b| b.kind == *b"uuid").count(), 2);
            assert!(layout.iter().any(|b| b.kind == *b"free"));
            let mut media = Vec::new();
            for atom in layout.iter().filter(|b| b.kind == *b"mdat") {
                let mut bytes = vec![0; (atom.size - atom.header) as usize];
                file.seek(SeekFrom::Start(atom.payload_start()))?;
                file.read_exact(&mut bytes)?;
                media.push(bytes);
            }
            assert_eq!(
                media,
                [b"VIDEO+MIC-AAC".to_vec(), b"VRCHAT-AAC-DATA".to_vec()]
            );
            let metadata = movie(&mut file, &layout)?;
            let children = atoms(&metadata)?;
            let mvhd = one(&children, b"mvhd")?;
            assert_eq!(movie_time(mvhd.body)?, (1000, 2000));
            assert_eq!(u32_at(mvhd.body, 96)?, 4);
            assert_eq!(one(&children, b"zzzz")?.body, b"opaque movie metadata");
            let tracks: Vec<_> = children
                .iter()
                .filter(|b| b.kind == *b"trak")
                .copied()
                .collect();
            assert_eq!(tracks.len(), 3);
            assert_eq!(
                tracks
                    .iter()
                    .map(|t| track_header(one(&atoms(t.body)?, b"tkhd")?))
                    .collect::<Result<Vec<_>>>()?,
                [(1, 1800), (2, 1800), (3, 2000)]
            );
            assert_eq!(handler(tracks[0])?, *b"vide");
            assert_eq!(handler(tracks[1])?, *b"soun");
            assert_eq!(handler(tracks[2])?, *b"soun");
            let original_metadata = {
                let mut file = File::open(&primary)?;
                let boxes = scan(&mut file)?;
                movie(&mut file, &boxes)?
            };
            let original_children = atoms(&original_metadata)?;
            assert_eq!(
                tracks[0].raw,
                original_children
                    .iter()
                    .find(|b| b.kind == *b"trak")
                    .unwrap()
                    .raw
            );
            let added = atoms(tracks[2].body)?;
            assert_eq!(u32_at(one(&added, b"tkhd")?.body, 0)? & 1, 0);
            assert_eq!(
                u32_at(one(&atoms(tracks[1].body)?, b"tkhd")?.body, 0)? & 1,
                1
            );
            assert_eq!(one(&added, b"uuid")?.body, b"opaque track metadata");
            let offsets = chunk_table(sample_table(tracks[2])?)?;
            assert_eq!(offsets.kind, *b"co64");
            let added_mdat = layout.iter().filter(|b| b.kind == *b"mdat").nth(1).unwrap();
            assert_eq!(u64_at(offsets.body, 8)?, added_mdat.payload_start());
            assert_eq!(u64_at(offsets.body, 16)?, added_mdat.payload_start() + 2);
            let edit_children = atoms(one(&added, b"edts")?.body)?;
            let edits = one(&edit_children, b"elst")?;
            assert_eq!(edits.body[0], 1);
            assert_eq!(u64_at(edits.body, 8)?, 100);
            assert_eq!(u64_at(edits.body, 28)?, 1900);
            assert_eq!(i64::from_be_bytes(edits.body[16..24].try_into()?), -1);
            assert_eq!(i64::from_be_bytes(edits.body[36..44].try_into()?), 1024);
            let mdia = atoms(one(&added, b"mdia")?.body)?;
            assert_eq!(movie_time(one(&mdia, b"mdhd")?.body)?, (48000, 96000));
            assert_eq!(&one(&mdia, b"hdlr")?.body[24..], b"VRChat audio\0");
            let original_output = fs::read(&output)?;
            assert!(add_audio_track(&primary, &game, &output).is_err());
            assert_eq!(
                fs::read(&output)?,
                original_output,
                "existing destination was overwritten or deleted"
            );
        }
        Ok(())
    }

    #[test]
    fn output_is_hidden_until_complete_and_publish_refuses_a_competing_file() -> Result<()> {
        for competing in [false, true] {
            let root = TestRoot::new()?;
            let primary = root.0.join("main.mp4");
            let game = root.0.join("game.m4a");
            let output = root.0.join("video.mp4");
            let main_before = fixture(&primary, true, false)?;
            let game_before = fixture(&game, false, false)?;
            let result = add_audio_track_with(&primary, &game, &output, || {
                ensure!(
                    !output.exists(),
                    "Unfinished MP4 was exposed before publication"
                );
                if competing {
                    fs::write(&output, b"existing user video")?;
                }
                Ok(())
            });
            if competing {
                assert!(result.is_err());
                assert_eq!(fs::read(&output)?, b"existing user video");
            } else {
                result?;
                scan(&mut File::open(&output)?)?;
            }
            assert_eq!(fs::read(&primary)?, main_before);
            assert_eq!(fs::read(&game)?, game_before);
            assert_eq!(fs::read_dir(&root.0)?.count(), 3, "temporary output leaked");
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn long_windows_paths_publish_and_remux_without_replacing_existing_files() -> Result<()> {
        use std::os::windows::ffi::OsStrExt;
        let root = TestRoot::new()?;
        let mut directory = root.0.join("long-path-segment-".repeat(5));
        while directory
            .join("source.tmp")
            .as_os_str()
            .encode_wide()
            .count()
            <= 320
        {
            directory = directory.join("another-segment-".repeat(5));
        }
        fs::create_dir_all(&directory)?;
        let source = directory.join("source.tmp");
        let output = directory.join("published.mp4");
        ensure!(
            source.as_os_str().encode_wide().count() > 260,
            "fixture is not a long path"
        );
        ensure!(
            !source.as_os_str().to_string_lossy().starts_with(r"\\?\"),
            "fixture must use ordinary Windows paths"
        );
        fs::write(&source, b"completed recording")?;
        // Control: Rust's standard file APIs support the same ordinary long path.
        let control = directory.join("renamed-control.tmp");
        fs::rename(&source, &control)?;
        assert_eq!(fs::read(&control)?, b"completed recording");
        fs::write(&source, b"completed recording")?;
        publish_complete(&source, &output)?;
        assert!(!source.exists());
        assert_eq!(fs::read(&output)?, b"completed recording");
        fs::write(&source, b"another recording")?;
        assert!(publish_complete(&source, &output).is_err());
        assert_eq!(fs::read(&source)?, b"another recording");
        assert_eq!(fs::read(&output)?, b"completed recording");

        let primary = directory.join("main.mp4");
        let game = directory.join("game.m4a");
        let combined = directory.join("combined.mp4");
        let main_before = fixture(&primary, true, false)?;
        let game_before = fixture(&game, false, false)?;
        add_audio_track_with(&primary, &game, &combined, || {
            ensure!(!combined.exists(), "unfinished long-path MP4 was exposed");
            Ok(())
        })?;
        scan(&mut File::open(&combined)?)?;
        assert_eq!(fs::read(&primary)?, main_before);
        assert_eq!(fs::read(&game)?, game_before);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn relative_windows_paths_publish_without_replacing_existing_files() -> Result<()> {
        let current = fs::canonicalize(std::env::current_dir()?)?;
        let root = TestRoot::in_directory(&current)?;
        assert_eq!(
            windows_publication_path(Path::new("not-yet-created.mp4"))?,
            current.join("not-yet-created.mp4")
        );
        // Keep the fixture on the current volume without depending on TEMP or
        // changing the process-wide current directory while other tests run.
        let name = root.0.file_name().context("Missing test directory name")?;
        let relative = Path::new(".").join(name).join("..").join(name);
        assert!(!relative.is_absolute());
        let source = relative.join("相対入力.tmp");
        let output = relative.join("相対出力.mp4");
        fs::write(&source, b"relative recording")?;
        publish_complete(&source, &output)?;
        assert!(!source.exists());
        assert_eq!(fs::read(&output)?, b"relative recording");
        fs::write(&source, b"keep this input")?;
        assert!(publish_complete(&source, &output).is_err());
        assert_eq!(fs::read(&source)?, b"keep this input");
        assert_eq!(fs::read(&output)?, b"relative recording");
        Ok(())
    }

    #[test]
    fn failed_publication_keeps_sources_and_removes_only_its_temporary_output() -> Result<()> {
        let root = TestRoot::new()?;
        let primary = root.0.join("main.mp4");
        let game = root.0.join("game.m4a");
        let output = root.0.join("video.mp4");
        let main_before = fixture(&primary, true, false)?;
        let game_before = fixture(&game, false, false)?;
        let result = add_audio_track_with(&primary, &game, &output, || {
            ensure!(
                !output.exists(),
                "Unfinished MP4 was exposed before publication"
            );
            bail!("injected publication failure")
        });
        assert!(format!("{:#}", result.unwrap_err()).contains("injected publication failure"));
        assert!(!output.exists());
        assert_eq!(fs::read(&primary)?, main_before);
        assert_eq!(fs::read(&game)?, game_before);
        assert_eq!(fs::read_dir(&root.0)?.count(), 2);
        Ok(())
    }

    #[test]
    fn co64_and_extended_boxes_handle_positions_above_four_gib() -> Result<()> {
        let size = u32::MAX as u64 + 4096;
        let mut header = Vec::new();
        header.extend(1u32.to_be_bytes());
        header.extend(b"mdat");
        header.extend(size.to_be_bytes());
        let atom = read_header(&mut Cursor::new(header), 0, size)?;
        assert_eq!(atom.size, size);
        assert_eq!(atom.header, 16);
        let mut body = vec![0, 0, 0, 0, 0, 0, 0, 1];
        body.extend(120u32.to_be_bytes());
        let bytes = boxed(b"stco", &body)?;
        let destination = u32::MAX as u64 + 1000;
        let patched = patch_offsets(
            atoms(&bytes)?[0],
            &[MediaRange {
                source: 100,
                end: 130,
                destination,
            }],
        )?;
        let patched = atoms(&patched)?[0];
        assert_eq!(patched.kind, *b"co64");
        assert_eq!(u64_at(patched.body, 8)?, destination + 20);
        let patched_again = patch_offsets(
            patched,
            &[MediaRange {
                source: destination,
                end: destination + 30,
                destination: 500,
            }],
        )?;
        assert_eq!(u64_at(atoms(&patched_again)?[0].body, 8)?, 520);
        Ok(())
    }

    #[test]
    fn movie_and_track_duration_promote_to_version_one_without_losing_metadata() -> Result<()> {
        let movie = header(1_000_000_000, 2000, 3)?;
        let big = scaled(7200, 1, 1_000_000_000)?;
        let movie = patch_movie_header(atoms(&movie)?[0], big, 4)?;
        let movie = atoms(&movie)?[0];
        assert_eq!(movie.body[0], 1);
        assert_eq!(movie_time(movie.body)?, (1_000_000_000, big));
        assert_eq!(u32_at(movie.body, 108)?, 4);
        let original = track(1, b"soun", 1, 7200, &[10], false, None)?;
        let tkhd = one(&atoms(atoms(&original)?[0].body)?, b"tkhd")?;
        let updated = patch_track_header(tkhd, 99, big, 7)?;
        let updated = atoms(&updated)?[0];
        assert_eq!(updated.body[0], 1);
        assert_eq!(track_header(updated)?, (99, big));
        assert_eq!(&updated.body[46..48], &7u16.to_be_bytes());
        assert_eq!(&updated.body[48..], &tkhd.body[36..]);
        Ok(())
    }

    #[test]
    fn cumulative_edit_scaling_keeps_media_time_and_rejects_unrepresentable_edits() -> Result<()> {
        let original = track(1, b"soun", 3, 3, &[10], false, Some(&[(1, -1), (2, 123)]))?;
        let children = atoms(atoms(&original)?[0].body)?;
        let edts = one(&children, b"edts")?;
        let (edits, duration) = patch_edits(edts, 3, 2)?;
        assert_eq!(duration, 2);
        let children = atoms(atoms(&edits)?[0].body)?;
        let edits = one(&children, b"elst")?;
        assert_eq!(u64_at(edits.body, 8)?, 1);
        assert_eq!(u64_at(edits.body, 28)?, 1);
        assert_eq!(i64::from_be_bytes(edits.body[36..44].try_into()?), 123);
        let narrow = track(
            1,
            b"soun",
            3,
            3,
            &[10],
            false,
            Some(&[(1, -1), (1, 0), (1, 1)]),
        )?;
        let children = atoms(atoms(&narrow)?[0].body)?;
        assert!(patch_edits(one(&children, b"edts")?, 3, 2).is_err());
        Ok(())
    }

    #[test]
    fn invalid_metadata_fails_before_output_and_keeps_both_originals() -> Result<()> {
        let root = TestRoot::new()?;
        let primary = root.0.join("main.mp4");
        let game = root.0.join("game.m4a");
        let output = root.0.join("combined.mp4");
        let main_before = fixture(&primary, true, false)?;
        let mut game_before = fixture(&game, false, false)?;
        // Change the self-contained URL reference into an external reference.
        let url = game_before.windows(4).position(|b| b == b"url ").unwrap();
        game_before[url + 7] = 0;
        fs::write(&game, &game_before)?;
        assert!(add_audio_track(&primary, &game, &output).is_err());
        assert!(!output.exists());
        assert_eq!(fs::read(&primary)?, main_before);
        assert_eq!(fs::read(&game)?, game_before);
        let malformed = [0, 0, 0, 7, b'f', b'r', b'e', b'e'];
        assert!(atoms(&malformed).is_err());
        let mut too_large = Vec::new();
        too_large.extend(1u32.to_be_bytes());
        too_large.extend(b"moov");
        too_large.extend((MAX_METADATA + 16).to_be_bytes());
        assert!(read_header(&mut Cursor::new(too_large), 0, 16).is_err());
        Ok(())
    }

    #[test]
    fn long_media_copy_is_bounded_and_propagates_output_backpressure() -> Result<()> {
        struct ZeroSource {
            at: u64,
            max_read: usize,
            read: u64,
        }
        impl Read for ZeroSource {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                self.max_read = self.max_read.max(bytes.len());
                self.read += bytes.len() as u64;
                bytes.fill(0);
                self.at += bytes.len() as u64;
                Ok(bytes.len())
            }
        }
        impl Seek for ZeroSource {
            fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
                if let SeekFrom::Start(at) = to {
                    self.at = at;
                    Ok(at)
                } else {
                    Err(io::Error::other("fixture only supports absolute seeks"))
                }
            }
        }
        struct FullDisk {
            left: usize,
        }
        impl Write for FullDisk {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if self.left == 0 {
                    return Err(io::Error::other("injected disk full"));
                }
                let n = self.left.min(bytes.len());
                self.left -= n;
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut source = ZeroSource {
            at: 0,
            max_read: 0,
            read: 0,
        };
        let mut buffer = vec![0; COPY_BUFFER];
        assert!(
            copy_range(
                &mut source,
                &mut FullDisk { left: 64 * 1024 },
                0,
                5 * 1024 * 1024 * 1024,
                &mut buffer
            )
            .is_err()
        );
        assert!(source.max_read <= COPY_BUFFER);
        assert_eq!(source.read, COPY_BUFFER as u64);
        Ok(())
    }
}
