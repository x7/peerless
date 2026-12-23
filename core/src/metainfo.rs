use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use sha1::{Digest, Sha1};

use crate::bencode::{self, Value};

pub type Hash = [u8; 20];

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub path: PathBuf,
    pub length: u64,
    pub offset: u64,
}

#[derive(Debug, Clone)]
pub struct Info {
    pub name: String,
    pub piece_length: u64,
    pub pieces: Vec<Hash>,
    pub files: Vec<FileEntry>,
    pub total: u64,
    pub private: bool,
    pub raw: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Metainfo {
    pub info_hash: Hash,
    pub info: Info,
    pub trackers: Vec<String>,
    pub comment: String,
}

pub fn sha1(data: &[u8]) -> Hash {
    Sha1::digest(data).into()
}

pub fn torrent_path(dir: &Path, hash: &Hash) -> PathBuf {
    dir.join("torrents").join(format!("{}.torrent", hex(hash)))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn parse_hex(s: &str) -> Option<Hash> {
    decode_hex(s)?.try_into().ok()
}

pub fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }

    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn clean_part(part: &[u8]) -> Result<String> {
    let s = String::from_utf8_lossy(part).into_owned();
    let bad = s.is_empty() || s == "." || s == ".." || s.contains('/') || s.contains('\0');
    if bad {
        bail!("unsafe path component {s:?}");
    }

    match cfg!(windows) {
        true => Ok(windows_name(&s)),
        false => Ok(s),
    }
}

fn windows_name(s: &str) -> String {
    let swapped: String = s.chars().map(|c| if c.is_control() || "\\:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let name = swapped.trim_end_matches(['.', ' ']);
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let numbered = ["COM", "LPT"].iter().any(|p| stem.strip_prefix(p).is_some_and(|n| n.chars().count() == 1 && "123456789\u{b9}\u{b2}\u{b3}".contains(n)));
    if name.is_empty() || numbered || ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) {
        return format!("_{name}");
    }

    name.to_string()
}

fn file_path(parts: &[Value]) -> Result<PathBuf> {
    let mut path = PathBuf::new();
    for p in parts {
        let raw = p.bytes().ok_or_else(|| anyhow!("path part is not a string"))?;
        path.push(clean_part(raw)?);
    }

    if path.as_os_str().is_empty() {
        bail!("empty file path");
    }

    Ok(path)
}

fn read_files(info: &Value, name: &str) -> Result<Vec<FileEntry>> {
    let list = match info.get("files").and_then(Value::list) {
        Some(list) => list,
        None => {
            let length = info.get("length").and_then(Value::int).ok_or_else(|| anyhow!("missing length"))?;

            return Ok(vec![FileEntry { path: PathBuf::from(name), length: u64::try_from(length)?, offset: 0 }]);
        }
    };

    let mut files = Vec::new();
    let mut offset = 0u64;
    for f in list {
        let length = u64::try_from(f.get("length").and_then(Value::int).ok_or_else(|| anyhow!("file without length"))?)?;
        let parts = f.get("path").and_then(Value::list).ok_or_else(|| anyhow!("file without path"))?;
        files.push(FileEntry { path: Path::new(name).join(file_path(parts)?), length, offset });
        offset = offset.checked_add(length).ok_or_else(|| anyhow!("torrent too large"))?;
    }

    if files.is_empty() {
        bail!("torrent has no files");
    }

    Ok(files)
}

impl Info {
    pub fn parse(raw: &[u8]) -> Result<Info> {
        let v = bencode::decode(raw).context("info dictionary is not valid bencode")?;
        let name = v.get("name").and_then(Value::bytes).ok_or_else(|| anyhow!("missing name"))?;
        let name = clean_part(name)?;
        let piece_length = v.get("piece length").and_then(Value::int).ok_or_else(|| anyhow!("missing piece length"))?;
        let piece_length = u64::try_from(piece_length)?;
        if piece_length == 0 || piece_length > 64 << 20 {
            bail!("unreasonable piece length {piece_length}");
        }

        let blob = v.get("pieces").and_then(Value::bytes).ok_or_else(|| anyhow!("missing pieces"))?;
        if blob.len() % 20 != 0 {
            bail!("pieces field has a bad length");
        }

        let pieces: Vec<Hash> = blob.chunks(20).map(|c| c.try_into().unwrap()).collect();
        let files = read_files(&v, &name)?;
        let total: u64 = files.iter().map(|f| f.length).sum();
        if total.div_ceil(piece_length) != pieces.len() as u64 {
            bail!("piece count does not match total size");
        }

        let private = v.get("private").and_then(Value::int) == Some(1);

        Ok(Info { name, piece_length, pieces, files, total, private, raw: raw.to_vec() })
    }

    pub fn piece_size(&self, index: usize) -> u64 {
        let start = index as u64 * self.piece_length;

        (self.total - start).min(self.piece_length)
    }

    pub fn piece_count(&self) -> usize {
        self.pieces.len()
    }

    pub fn display_path(&self, file: usize) -> String {
        let path = &self.files[file].path;
        let inner = path.strip_prefix(&self.name).unwrap_or(path);
        if inner.as_os_str().is_empty() {
            return self.name.clone();
        }

        inner.to_string_lossy().into_owned()
    }

    pub fn file_pieces(&self, file: usize) -> std::ops::Range<usize> {
        let f = &self.files[file];
        if f.length == 0 {
            return 0..0;
        }

        let first = (f.offset / self.piece_length) as usize;
        let last = ((f.offset + f.length - 1) / self.piece_length) as usize;

        first..last + 1
    }
}

fn trackers(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let tiers = v.get("announce-list").and_then(Value::list).unwrap_or(&[]);
    for url in tiers.iter().filter_map(Value::list).flatten().filter_map(Value::str) {
        if !out.contains(&url) {
            out.push(url);
        }
    }

    let main = v.get("announce").and_then(Value::str);
    if let Some(url) = main.filter(|u| !out.contains(u)) {
        out.insert(0, url);
    }

    out
}

impl Metainfo {
    pub fn parse(data: &[u8]) -> Result<Metainfo> {
        let v = bencode::decode(data).context("not a valid .torrent file")?;
        let raw = bencode::raw_value(data, "info")?.ok_or_else(|| anyhow!("missing info dictionary"))?;
        let info = Info::parse(raw)?;
        let comment = v.get("comment").and_then(Value::str).unwrap_or_default();

        Ok(Metainfo { info_hash: sha1(raw), info, trackers: trackers(&v), comment })
    }

    pub fn from_info(raw: &[u8], trackers: Vec<String>) -> Result<Metainfo> {
        let info = Info::parse(raw)?;

        Ok(Metainfo { info_hash: sha1(raw), info, trackers, comment: String::new() })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = b"d".to_vec();
        if let Some(first) = self.trackers.first() {
            out.extend_from_slice(&bencode::text("announce").encode());
            out.extend_from_slice(&bencode::text(first).encode());
            let tiers = Value::List(self.trackers.iter().map(|t| Value::List(vec![bencode::text(t)])).collect());
            out.extend_from_slice(&bencode::text("announce-list").encode());
            out.extend_from_slice(&tiers.encode());
        }

        if !self.comment.is_empty() {
            out.extend_from_slice(&bencode::text("comment").encode());
            out.extend_from_slice(&bencode::text(&self.comment).encode());
        }

        out.extend_from_slice(&bencode::text("info").encode());
        out.extend_from_slice(&self.info.raw);
        out.push(b'e');

        out
    }
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(root, &p, out)?;
            continue;
        }

        out.push(p.strip_prefix(root)?.to_path_buf());
    }

    Ok(())
}

fn path_list(rel: &Path) -> Value {
    let parts = rel.components().filter_map(|c| match c {
        Component::Normal(s) => Some(bencode::text(&s.to_string_lossy())),
        _ => None,
    });

    Value::List(parts.collect())
}

fn feed(data: &[u8], buf: &mut Vec<u8>, blob: &mut Vec<u8>, piece_length: usize) {
    let mut rest = data;
    while !rest.is_empty() {
        let take = (piece_length - buf.len()).min(rest.len());
        buf.extend_from_slice(&rest[..take]);
        rest = &rest[take..];
        if buf.len() == piece_length {
            blob.extend_from_slice(&sha1(buf));
            buf.clear();
        }
    }
}

fn hash_pieces(paths: &[PathBuf], piece_length: u64) -> Result<Vec<u8>> {
    let mut blob = Vec::new();
    let mut buf = Vec::with_capacity(piece_length as usize);
    for p in paths {
        let data = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
        feed(&data, &mut buf, &mut blob, piece_length as usize);
    }

    if !buf.is_empty() {
        blob.extend_from_slice(&sha1(&buf));
    }

    Ok(blob)
}

pub fn create(source: &Path, piece_length: u64, trackers: Vec<String>) -> Result<Metainfo> {
    let name = source.file_name().ok_or_else(|| anyhow!("source has no name"))?.to_string_lossy().into_owned();
    let mut pairs = vec![("name", bencode::text(&name)), ("piece length", Value::Int(piece_length as i64))];
    if source.is_file() {
        let blob = hash_pieces(&[source.to_path_buf()], piece_length)?;
        pairs.push(("length", Value::Int(std::fs::metadata(source)?.len() as i64)));
        pairs.push(("pieces", Value::Bytes(blob)));
        let raw = bencode::dict(pairs).encode();

        return Metainfo::from_info(&raw, trackers);
    }

    let mut rel = Vec::new();
    walk(source, source, &mut rel)?;
    let full: Vec<PathBuf> = rel.iter().map(|r| source.join(r)).collect();
    let mut files = Vec::new();
    for (r, f) in rel.iter().zip(&full) {
        let length = std::fs::metadata(f)?.len() as i64;
        files.push(bencode::dict(vec![("length", Value::Int(length)), ("path", path_list(r))]));
    }

    pairs.push(("files", Value::List(files)));
    pairs.push(("pieces", Value::Bytes(hash_pieces(&full, piece_length)?)));
    let raw = bencode::dict(pairs).encode();

    Metainfo::from_info(&raw, trackers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peerless-meta-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        dir
    }

    #[test]
    fn creates_and_parses_multi_file() {
        let dir = temp("multi");
        let src = dir.join("album");
        std::fs::create_dir_all(src.join("disc 2")).unwrap();
        std::fs::write(src.join("a.txt"), vec![1u8; 70_000]).unwrap();
        std::fs::write(src.join("disc 2/b.bin"), vec![2u8; 5]).unwrap();
        let m = create(&src, 32 * 1024, vec!["http://t.example/announce".into()]).unwrap();
        let again = Metainfo::parse(&m.to_bytes()).unwrap();
        assert_eq!(again.info_hash, m.info_hash);
        assert_eq!(again.info.total, 70_005);
        assert_eq!(again.info.piece_count(), 3);
        assert_eq!(again.info.files[1].path, PathBuf::from("album/disc 2/b.bin"));
        assert_eq!(again.info.files[1].offset, 70_000);
        assert_eq!(again.info.piece_size(2), 70_005 - 65_536);
        assert_eq!(again.trackers, vec!["http://t.example/announce".to_string()]);
    }

    #[test]
    fn saved_copy_keeps_the_comment() {
        let info = bencode::dict(vec![("length", Value::Int(5)), ("name", bencode::text("a.txt")), ("piece length", Value::Int(16384)), ("pieces", Value::Bytes(sha1(b"hello").to_vec()))]).encode();
        let mut data = b"d8:announce19:http://t.example/an7:comment14:Ripped by Jane4:info".to_vec();
        data.extend_from_slice(&info);
        data.push(b'e');
        let m = Metainfo::parse(&data).unwrap();
        assert_eq!(m.comment, "Ripped by Jane");

        let again = Metainfo::parse(&m.to_bytes()).unwrap();
        assert_eq!(again.comment, "Ripped by Jane");
        assert_eq!(again.info_hash, m.info_hash);
    }

    #[test]
    fn makes_names_windows_can_store() {
        assert_eq!(windows_name("..\\..\\evil.exe"), ".._.._evil.exe");
        assert_eq!(windows_name("C:\\evil.exe"), "C__evil.exe");
        assert_eq!(windows_name("Show: Part 1?.mkv"), "Show_ Part 1_.mkv");
        assert_eq!(windows_name("notes. "), "notes");
        assert_eq!(windows_name("nul.txt"), "_nul.txt");
        assert_eq!(windows_name("COM1"), "_COM1");
        assert_eq!(windows_name(".. ."), "_");
        assert_eq!(windows_name("Console.log"), "Console.log");
    }

    #[test]
    fn rejects_path_escape() {
        let files = Value::List(vec![bencode::dict(vec![("length", Value::Int(1)), ("path", Value::List(vec![bencode::text("..")]))])]);
        let raw = bencode::dict(vec![("name", bencode::text("x")), ("piece length", Value::Int(16384)), ("pieces", Value::Bytes(vec![0; 20])), ("files", files)]).encode();
        assert!(Info::parse(&raw).is_err());
    }

    #[test]
    fn hex_round_trip() {
        let h = sha1(b"abc");
        assert_eq!(parse_hex(&hex(&h)), Some(h));
        assert_eq!(hex(&h), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }
}
