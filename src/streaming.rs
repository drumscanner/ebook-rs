//! Streaming EPUB access: open a (possibly huge) EPUB through a [`ByteSource`] **without** reading
//! it into memory, and serve large media entries (audio/video of read-along books) by byte range.
//!
//! * Only the ZIP central directory and the small "content" entries (OPF, NAV, XHTML, SMIL, CSS,
//!   images) are read — by range — and loaded into an ordinary [`Book`].
//! * Entries classified as streamed media (see [`StreamingOptions`]) are indexed but never loaded;
//!   [`StreamingEpub::read_media_range`] reads any byte range of them straight from the source.
//!   For *stored* (uncompressed) entries this is a single range read; audio containers are
//!   already compressed, so EPUB packagers store them.
//!
//! The same code works for local files ([`crate::pool::FileByteSource`]) and remote sources
//! (object storage / HTTP Range via [`crate::pool::CallbackByteSource`]).

use crate::archive::EpubArchive;
use crate::book::Book;
use crate::error::EbookError;
use crate::pool::ByteSource;
use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

/// Which archive entries are treated as streamed media instead of being loaded into memory.
#[derive(Debug, Clone)]
pub struct StreamingOptions {
    /// Entries with these (lowercase) extensions are streamed.
    pub media_extensions: Vec<String>,
    /// Any other entry whose uncompressed size exceeds this is streamed too.
    pub max_inline_bytes: u64,
}

impl Default for StreamingOptions {
    fn default() -> Self {
        Self {
            media_extensions: ["mp3", "mp4", "m4a", "m4b", "aac", "ogg", "oga", "opus", "wav", "flac", "webm", "mka", "mkv", "mov"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            max_inline_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Location of a streamed entry inside the archive file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaEntry {
    /// Absolute offset of the entry's data in the source.
    pub data_start: u64,
    /// Bytes occupied in the archive (== file size when `stored`).
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    /// `true` when the data is not compressed, so byte ranges map 1:1 onto the source.
    pub stored: bool,
}

/// An EPUB opened through a [`ByteSource`]: a regular [`Book`] plus range access to big media.
pub struct StreamingEpub {
    pub book: Book,
    source: Arc<dyn ByteSource>,
    media: HashMap<String, MediaEntry>,
}

impl StreamingEpub {
    pub fn open(source: Arc<dyn ByteSource>, opts: &StreamingOptions) -> Result<Self, EbookError> {
        let reader = RangeReader::new(source.clone())?;
        let mut zip = zip::ZipArchive::new(reader).map_err(|e| EbookError::Zip(e.to_string()))?;
        let mut archive = EpubArchive::empty();
        let mut media = HashMap::new();

        for i in 0..zip.len() {
            let (name, entry) = {
                let f = zip.by_index_raw(i).map_err(|e| EbookError::Zip(e.to_string()))?;
                if f.is_dir() {
                    continue;
                }
                let name = f.name().map_err(|e| EbookError::Zip(e.to_string()))?.into_owned();
                let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
                let streamed = opts.media_extensions.iter().any(|e| *e == ext) || f.size() > opts.max_inline_bytes;
                let entry = streamed.then(|| MediaEntry {
                    data_start: f.data_start().unwrap_or(0),
                    compressed_size: f.compressed_size(),
                    uncompressed_size: f.size(),
                    stored: f.compression() == zip::CompressionMethod::Stored,
                });
                (name, entry)
            };
            match entry {
                Some(e) => {
                    media.insert(name, e);
                }
                None => {
                    let mut f = zip.by_index(i).map_err(|e| EbookError::Zip(e.to_string()))?;
                    let mut buf = Vec::with_capacity(f.size() as usize);
                    f.read_to_end(&mut buf)?;
                    archive.insert(&name, buf);
                }
            }
        }
        let book = Book::from_archive_with_passphrase(archive, None)?;
        Ok(Self { book, source, media })
    }

    pub fn media_entry(&self, path: &str) -> Option<&MediaEntry> {
        self.media.get(path)
    }

    pub fn media_paths(&self) -> impl Iterator<Item = &str> {
        self.media.keys().map(String::as_str)
    }

    /// Length of a resource in bytes (streamed media or ordinary archive entry).
    pub fn resource_len(&self, path: &str) -> Option<u64> {
        match self.media.get(path) {
            Some(m) => Some(m.uncompressed_size),
            None => self.book.get_resource_bytes(path).ok().map(|(b, _)| b.len() as u64),
        }
    }

    /// Read `len` bytes at `offset` of a streamed media entry. Reads are clamped to the entry end.
    /// Compressed (non-stored) media is not seekable and yields an error.
    pub fn read_media_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>, EbookError> {
        let m = self.media.get(path).ok_or_else(|| EbookError::NotFound(path.to_string()))?;
        if !m.stored {
            return Err(EbookError::InvalidFormat(format!("{path} is compressed; range access unsupported")));
        }
        if offset >= m.uncompressed_size {
            return Ok(Vec::new());
        }
        let len = (len as u64).min(m.uncompressed_size - offset) as usize;
        self.source.read_range(m.data_start + offset, len)
    }
}

/// `Read + Seek` adapter over a [`ByteSource`] with a small read-ahead window, so that `zip` can
/// parse the central directory and individual entries via a handful of range reads.
struct RangeReader {
    source: Arc<dyn ByteSource>,
    len: u64,
    pos: u64,
    window_start: u64,
    window: Vec<u8>,
}

const WINDOW: usize = 256 * 1024;

impl RangeReader {
    fn new(source: Arc<dyn ByteSource>) -> Result<Self, EbookError> {
        let len = source.len()?;
        Ok(Self { source, len, pos: 0, window_start: 0, window: Vec::new() })
    }
}

impl Read for RangeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.len {
            return Ok(0);
        }
        let in_window = self.pos >= self.window_start && self.pos < self.window_start + self.window.len() as u64;
        if !in_window {
            // Large reads bypass the window; small ones fetch a whole window.
            let want = buf.len().max(WINDOW);
            let data = self.source.read_range(self.pos, want).map_err(|e| io::Error::other(e.to_string()))?;
            if data.is_empty() {
                return Ok(0);
            }
            self.window_start = self.pos;
            self.window = data;
        }
        let off = (self.pos - self.window_start) as usize;
        let n = buf.len().min(self.window.len() - off);
        buf[..n].copy_from_slice(&self.window[off..off + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for RangeReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let new = match from {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = new.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek out of range"))?;
        Ok(self.pos)
    }
}
