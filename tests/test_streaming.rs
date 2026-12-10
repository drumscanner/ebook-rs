use ebook_rs::pool::{ByteSource, FileByteSource};
use ebook_rs::{StreamingEpub, StreamingOptions};
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Source wrapper counting the bytes actually requested.
struct Counting(FileByteSource, Arc<AtomicU64>);
impl ByteSource for Counting {
    fn len(&self) -> Result<u64, ebook_rs::EbookError> { self.0.len() }
    fn read_range(&self, o: u64, l: usize) -> Result<Vec<u8>, ebook_rs::EbookError> {
        let v = self.0.read_range(o, l)?;
        self.1.fetch_add(v.len() as u64, Ordering::SeqCst);
        Ok(v)
    }
}

fn build_epub(path: &std::path::Path, audio: &[u8]) {
    let f = std::fs::File::create(path).unwrap();
    let mut z = zip::ZipWriter::new(f);
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    z.start_file("mimetype", stored).unwrap();
    z.write_all(b"application/epub+zip").unwrap();
    z.start_file("META-INF/container.xml", stored).unwrap();
    z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
    z.start_file("OEBPS/content.opf", stored).unwrap();
    z.write_all(br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>T</dc:title><dc:identifier id="id">x</dc:identifier><dc:language>en</dc:language></metadata><manifest><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml" media-overlay="o1"/><item id="o1" href="c1.smil" media-type="application/smil+xml"/><item id="a" href="a.mp4" media-type="audio/mp4"/></manifest><spine><itemref idref="c1"/></spine></package>"#).unwrap();
    z.start_file("OEBPS/c1.xhtml", stored).unwrap();
    z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><p><span id="s1">Hello.</span></p></body></html>"#).unwrap();
    z.start_file("OEBPS/c1.smil", stored).unwrap();
    z.write_all(br#"<smil xmlns="http://www.w3.org/ns/SMIL" version="3.0"><body><seq id="q"><par id="p1"><text src="c1.xhtml#s1"/><audio src="a.mp4" clipBegin="0s" clipEnd="1s"/></par></seq></body></smil>"#).unwrap();
    z.start_file("OEBPS/a.mp4", stored).unwrap();
    z.write_all(audio).unwrap();
    z.finish().unwrap();
}

#[test]
fn streams_media_without_loading_it() {
    let dir = std::env::temp_dir().join(format!("ebook-rs-stream-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t.epub");
    let audio: Vec<u8> = (0..8_000_000u32).map(|i| (i % 251) as u8).collect();
    build_epub(&path, &audio);

    let counter = Arc::new(AtomicU64::new(0));
    let src = Arc::new(Counting(FileByteSource::new(&path), counter.clone()));
    let epub = StreamingEpub::open(src, &StreamingOptions::default()).unwrap();

    // Opening must not have pulled the 8 MB audio.
    assert!(counter.load(Ordering::SeqCst) < 1_000_000, "read {}", counter.load(Ordering::SeqCst));
    assert!(epub.book.media_overlay_for_section(0).is_some());
    let e = epub.media_entry("OEBPS/a.mp4").expect("audio indexed");
    assert!(e.stored);
    assert_eq!(e.uncompressed_size, audio.len() as u64);

    let chunk = epub.read_media_range("OEBPS/a.mp4", 1_234_567, 1000).unwrap();
    assert_eq!(chunk, audio[1_234_567..1_235_567]);
    let tail = epub.read_media_range("OEBPS/a.mp4", audio.len() as u64 - 10, 100).unwrap();
    assert_eq!(tail, audio[audio.len() - 10..]);
    assert!(epub.read_media_range("OEBPS/a.mp4", audio.len() as u64, 10).unwrap().is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn creator_roles_are_parsed() {
    let dir = std::env::temp_dir().join(format!("ebook-rs-roles-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("r.epub");
    let f = std::fs::File::create(&path).unwrap();
    let mut z = zip::ZipWriter::new(f);
    let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    z.start_file("mimetype", o).unwrap();
    z.write_all(b"application/epub+zip").unwrap();
    z.start_file("META-INF/container.xml", o).unwrap();
    z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="c.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
    z.start_file("c.opf", o).unwrap();
    z.write_all(br##"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" xmlns:opf="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>T</dc:title><dc:identifier id="id">x</dc:identifier><dc:language>en</dc:language>
<dc:creator id="a">Ann Author</dc:creator><meta refines="#a" property="role" scheme="marc:relators">aut</meta>
<dc:creator id="n">Nick Narrator</dc:creator><meta refines="#n" property="role" scheme="marc:relators">NRT</meta>
<dc:creator opf:role="ill">Ivy Illustrator</dc:creator><dc:creator>Plain Person</dc:creator>
</metadata><manifest><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"##).unwrap();
    z.start_file("c1.xhtml", o).unwrap();
    z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><p>x</p></body></html>"#).unwrap();
    z.finish().unwrap();

    let epub = StreamingEpub::open(Arc::new(ebook_rs::pool::FileByteSource::new(&path)), &StreamingOptions::default()).unwrap();
    let credits: Vec<(String, Option<String>)> = epub.book.metadata().credits.iter().map(|c| (c.name.clone(), c.role.clone())).collect();
    assert_eq!(
        credits,
        [
            ("Ann Author".to_string(), Some("aut".to_string())),
            ("Nick Narrator".to_string(), Some("nrt".to_string())),
            ("Ivy Illustrator".to_string(), Some("ill".to_string())),
            ("Plain Person".to_string(), None),
        ]
    );
    assert_eq!(epub.book.metadata().creators.len(), 4);
    std::fs::remove_dir_all(&dir).ok();
}
