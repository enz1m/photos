use std::fs::File;
use std::io::BufReader;
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use crate::raster::open_media;

#[derive(Clone, Debug, PartialEq)]
pub struct Pairing {
    id: Option<Vec<u8>>,
    candidates: Vec<(PathBuf, crate::catalog::Revision)>,
    pub movie: Option<PathBuf>,
}

impl Pairing {
    pub fn revision(&self, movie: &Path) -> Option<crate::catalog::Revision> {
        self.candidates
            .iter()
            .find(|(path, _)| path == movie)
            .map(|(_, revision)| *revision)
    }
}

pub(crate) fn pairing(still: &Path, cached: Option<&Pairing>) -> Pairing {
    let candidates: Vec<_> = ["mov", "MOV", "mp4", "MP4"]
        .into_iter()
        .filter_map(|ext| {
            let path = still.with_extension(ext);
            let meta = path.symlink_metadata().ok()?;
            meta.is_file().then(|| {
                let revision = crate::catalog::Revision::at(&path, &meta);
                (path, revision)
            })
        })
        .collect();
    if let Some(old) = cached
        && old.candidates == candidates
    {
        return old.clone();
    }
    if candidates.is_empty() {
        return Pairing {
            id: None,
            candidates,
            movie: None,
        };
    }
    let id = match cached {
        Some(old) => old.id.clone(),
        None => still_id(still),
    };
    let movie = id.as_ref().and_then(|id| {
        candidates.iter().find_map(|(path, _)| {
            movie_id(path)
                .filter(|other| other.eq_ignore_ascii_case(id))
                .map(|_| path.clone())
        })
    });
    Pairing {
        id,
        candidates,
        movie,
    }
}

fn still_id(path: &Path) -> Option<Vec<u8>> {
    let mut reader = BufReader::new(open_media(path).ok()?);
    let exif = exif::Reader::new().read_from_container(&mut reader).ok()?;
    let field = exif.get_field(exif::Tag::MakerNote, exif::In::PRIMARY)?;
    let exif::Value::Undefined(note, _) = &field.value else {
        return None;
    };
    // Apple stores tag 17 in a big-endian IFD with offsets relative to the maker note.
    let directory = note.strip_prefix(b"Apple iOS\0\0\x01MM")?;
    let count = u16::from_be_bytes(directory.get(..2)?.try_into().ok()?);
    for entry in directory[2..].as_chunks::<12>().0.iter().take(count.into()) {
        if entry[..8] == *b"\0\x11\0\x02\0\0\0\x25" {
            let start = u32::from_be_bytes(entry[8..].try_into().ok()?) as usize;
            let value = note.get(start..)?.get(..37)?.strip_suffix(&[0])?;
            return Some(value.to_vec());
        }
    }
    None
}

fn atom(file: &File, range: Range<u64>, name: &[u8; 4]) -> Option<(u32, Range<u64>)> {
    let mut pos = range.start;
    for index in 1..=4096 {
        let mut header = [0; 8];
        if pos + 8 > range.end {
            return None;
        }
        file.read_exact_at(&mut header, pos).ok()?;
        let size = u32::from_be_bytes(header[..4].try_into().ok()?);
        let end = pos + u64::from(size);
        if size < 8 || end > range.end {
            return None;
        }
        if &header[4..] == name {
            return Some((index, pos + 8..end));
        }
        pos = end;
    }
    None
}

fn movie_id(path: &Path) -> Option<Vec<u8>> {
    let file = open_media(path).ok()?;
    let (_, moov) = atom(&file, 0..file.metadata().ok()?.len(), b"moov")?;
    let (_, meta) = atom(&file, moov.clone(), b"meta").or_else(|| {
        let (_, udta) = atom(&file, moov, b"udta")?;
        atom(&file, udta, b"meta")
    })?;
    let meta = if read::<4>(&file, meta.clone())? == [0; 4] {
        meta.start + 4..meta.end
    } else {
        meta
    };
    let (_, keys) = atom(&file, meta.clone(), b"keys")?;
    let mut entries = keys.start + 8..keys.end;
    let mut index = 0u32;
    loop {
        let (offset, key) = atom(&file, entries.clone(), b"mdta")?;
        index += offset;
        const KEY: &[u8] = b"com.apple.quicktime.content.identifier";
        if key.end - key.start == KEY.len() as u64
            && read::<{ KEY.len() }>(&file, key.clone())? == KEY
        {
            break;
        }
        entries.start = key.end;
        if index > 4096 {
            return None;
        }
    }
    let (_, list) = atom(&file, meta, b"ilst")?;
    let (_, item) = atom(&file, list, &index.to_be_bytes())?;
    let (_, data) = atom(&file, item, b"data")?;
    if data.end - data.start != 44 {
        return None;
    }
    Some(read::<36>(&file, data.start + 8..data.end)?.to_vec())
}

fn read<const N: usize>(file: &File, range: Range<u64>) -> Option<[u8; N]> {
    if range.start + N as u64 > range.end {
        return None;
    }
    let mut bytes = [0; N];
    file.read_exact_at(&mut bytes, range.start).ok()?;
    Some(bytes)
}
