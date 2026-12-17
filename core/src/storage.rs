use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};

use crate::metainfo::{Info, sha1};
use crate::picker::Bitfield;

pub struct Storage {
    root: PathBuf,
    info: Info,
    open: Mutex<HashMap<usize, File>>,
}

struct Span {
    file: usize,
    at: u64,
    len: usize,
}

#[cfg(unix)]
fn write_at(f: &File, data: &[u8], at: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, data, at)
}

#[cfg(unix)]
fn read_at(f: &File, buf: &mut [u8], at: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(f, buf, at)
}

#[cfg(windows)]
fn write_at(f: &File, data: &[u8], at: u64) -> std::io::Result<()> {
    let mut done = 0;
    while done < data.len() {
        done += match std::os::windows::fs::FileExt::seek_write(f, &data[done..], at + done as u64)? {
            0 => return Err(std::io::ErrorKind::WriteZero.into()),
            n => n,
        };
    }

    Ok(())
}

#[cfg(windows)]
fn read_at(f: &File, buf: &mut [u8], at: u64) -> std::io::Result<()> {
    let mut done = 0;
    while done < buf.len() {
        done += match std::os::windows::fs::FileExt::seek_read(f, &mut buf[done..], at + done as u64)? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => n,
        };
    }

    Ok(())
}

impl Storage {
    pub fn new(root: &Path, info: Info) -> Storage {
        Storage { root: root.to_path_buf(), info, open: Mutex::new(HashMap::new()) }
    }

    pub fn path(&self, file: usize) -> PathBuf {
        self.root.join(&self.info.files[file].path)
    }

    fn spans(&self, offset: u64, len: usize) -> Vec<Span> {
        let mut out = Vec::new();
        let end = offset + len as u64;
        let first = self.info.files.partition_point(|f| f.offset + f.length <= offset);
        for (i, f) in self.info.files.iter().enumerate().skip(first) {
            let f_end = f.offset + f.length;
            if f.offset >= end {
                break;
            }

            if f.length == 0 || f_end <= offset {
                continue;
            }

            let from = offset.max(f.offset);
            let to = end.min(f_end);
            out.push(Span { file: i, at: from - f.offset, len: (to - from) as usize });
        }

        out
    }

    fn with_file<T>(&self, idx: usize, create: bool, op: impl FnOnce(&File) -> std::io::Result<T>) -> Result<T> {
        let mut open = self.open.lock().unwrap();
        if !open.contains_key(&idx) {
            let path = self.path(idx);
            if create {
                std::fs::create_dir_all(path.parent().unwrap_or(&self.root))?;
            }

            let f = OpenOptions::new().read(true).write(true).create(create).truncate(false).open(&path).with_context(|| format!("opening {}", path.display()))?;
            if create && f.metadata()?.len() != self.info.files[idx].length {
                f.set_len(self.info.files[idx].length)?;
            }

            open.insert(idx, f);
        }

        Ok(op(&open[&idx])?)
    }

    pub fn write(&self, index: u32, begin: u32, data: &[u8]) -> Result<()> {
        let offset = index as u64 * self.info.piece_length + begin as u64;
        if offset + data.len() as u64 > self.info.total {
            bail!("write past end of torrent");
        }

        let mut done = 0;
        for s in self.spans(offset, data.len()) {
            self.with_file(s.file, true, |f| write_at(f, &data[done..done + s.len], s.at))?;
            done += s.len;
        }

        Ok(())
    }

    pub fn read(&self, index: u32, begin: u32, len: usize) -> Result<Vec<u8>> {
        let offset = index as u64 * self.info.piece_length + begin as u64;
        if offset + len as u64 > self.info.total {
            bail!("read past end of torrent");
        }

        let mut out = vec![0u8; len];
        let mut done = 0;
        for s in self.spans(offset, len) {
            self.with_file(s.file, false, |f| read_at(f, &mut out[done..done + s.len], s.at))?;
            done += s.len;
        }

        Ok(out)
    }

    pub fn verify(&self, index: u32) -> bool {
        let size = self.info.piece_size(index as usize) as usize;

        self.read(index, 0, size).map(|d| sha1(&d) == self.info.pieces[index as usize]).unwrap_or(false)
    }

    fn piece_files_exist(&self, index: usize) -> bool {
        let offset = index as u64 * self.info.piece_length;
        let spans = self.spans(offset, self.info.piece_size(index) as usize);

        spans.iter().all(|s| std::fs::metadata(self.path(s.file)).map(|m| m.len() == self.info.files[s.file].length).unwrap_or(false))
    }

    pub fn check(&self, progress: impl Fn(usize)) -> Bitfield {
        let n = self.info.piece_count();
        let mut have = Bitfield::new(n);
        for i in 0..n {
            progress(i);
            if self.piece_files_exist(i) && self.verify(i as u32) {
                have.set(i, true);
            }
        }

        self.open.lock().unwrap().clear();

        have
    }

    pub fn touch_empty(&self) {
        for i in (0..self.info.files.len()).filter(|&i| self.info.files[i].length == 0) {
            let path = self.path(i);
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }

            let _ = OpenOptions::new().write(true).create(true).truncate(false).open(&path);
        }
    }

    pub fn close(&self) {
        self.open.lock().unwrap().clear();
    }

    pub fn file_progress(&self, have: &Bitfield) -> Vec<u64> {
        let pl = self.info.piece_length;
        let mut out = vec![0u64; self.info.files.len()];
        for i in have.ones() {
            for s in self.spans(i as u64 * pl, self.info.piece_size(i) as usize) {
                out[s.file] += s.len as u64;
            }
        }

        out
    }

    pub fn delete_files(&self) {
        self.close();
        for i in 0..self.info.files.len() {
            let _ = std::fs::remove_file(self.path(i));
        }

        let top = self.root.join(&self.info.name);
        if top.is_dir() {
            let _ = remove_empty(&top);
        }
    }
}

fn remove_empty(dir: &Path) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            remove_empty(&p)?;
        }
    }

    std::fs::remove_dir(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metainfo::create;

    #[test]
    fn writes_across_files_and_verifies() {
        let dir = std::env::temp_dir().join(format!("peerless-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src = dir.join("src/pack");
        std::fs::create_dir_all(&src).unwrap();
        let a: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        let b: Vec<u8> = (0..30_000u32).map(|i| (i % 13) as u8).collect();
        std::fs::write(src.join("a"), &a).unwrap();
        std::fs::write(src.join("b"), &b).unwrap();
        let m = create(&src, 16 * 1024, vec![]).unwrap();

        let out = dir.join("out");
        let st = Storage::new(&out, m.info.clone());
        let joined: Vec<u8> = a.iter().chain(b.iter()).copied().collect();
        for i in 0..m.info.piece_count() {
            let start = i * 16 * 1024;
            let end = (start + 16 * 1024).min(joined.len());
            st.write(i as u32, 0, &joined[start..end]).unwrap();
            assert!(st.verify(i as u32));
        }

        assert_eq!(std::fs::read(out.join("pack/a")).unwrap(), a);
        assert_eq!(std::fs::read(out.join("pack/b")).unwrap(), b);
        assert!(st.check(|_| {}).all());
        assert_eq!(st.file_progress(&Bitfield::full(m.info.piece_count())), vec![20_000, 30_000]);
        assert_eq!(st.read(1, 100, 10).unwrap(), joined[16 * 1024 + 100..16 * 1024 + 110].to_vec());

        st.write(0, 0, &[9; 10]).unwrap();
        assert!(!st.verify(0));
        st.delete_files();
        assert!(!out.join("pack").exists());
    }
}
