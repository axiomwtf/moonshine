//! Fetch, verify, extract (§5: fetch source, verify sha256, compile).

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub fn download(url: &str, dest: &Path) -> Result<u64> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let resp = ureq::get(url)
        .timeout(std::time::Duration::from_secs(300))
        .call()
        .with_context(|| format!("fetching {url}"))?;
    let expected = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok());
    let mut reader = resp.into_reader();
    let mut file = std::fs::File::create(dest)?;
    let mut n = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buf)?;
        if read == 0 {
            break;
        }
        file.write_all(&buf[..read])?;
        n += read as u64;
    }
    if let Some(len) = expected {
        ensure!(n == len, "download truncated: got {n} of {len} bytes");
    }
    Ok(n)
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h)?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Archives: .tar.gz / .tgz / .tar.xz / .tar.bz2. Anything else is a
/// clear error, not a silent wrong extract.
pub fn extract_tarball(archive: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    let name = archive.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let f = std::fs::File::open(archive)?;
    let reader: Box<dyn std::io::Read> = if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Box::new(flate2::read::GzDecoder::new(f))
    } else if name.ends_with(".tar.xz") {
        Box::new(xz2::read::XzDecoder::new(f))
    } else if name.ends_with(".tar.bz2") {
        Box::new(bzip2::read::BzDecoder::new(f))
    } else {
        bail!("unsupported archive format: {name} (.tar.gz / .tgz / .tar.xz / .tar.bz2)")
    };
    tar::Archive::new(reader)
        .unpack(dest)
        .with_context(|| format!("extracting {}", archive.display()))?;
    Ok(())
}

/// If the archive unpacked into exactly one top-level directory, the
/// build root is inside it.
pub fn build_root(dest: &Path) -> PathBuf {
    let entries: Vec<PathBuf> = std::fs::read_dir(dest)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .collect();
    if entries.len() == 1 && entries[0].is_dir() {
        return entries[0].clone();
    }
    dest.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_single_top_level_dir() {
        let root = std::env::temp_dir().join(format!("shine-fetch-{}", std::process::id()));
        let pkg = root.join("pkg");
        let _ = std::fs::remove_dir_all(&pkg);
        std::fs::create_dir_all(pkg.join("hello-1.0/src")).unwrap();
        std::fs::write(pkg.join("hello-1.0/README"), "x").unwrap();
        assert_eq!(build_root(&pkg), pkg.join("hello-1.0"));
    }

    #[test]
    fn no_flatten_when_multiple_entries() {
        let root = std::env::temp_dir().join(format!("shine-fetch2-{}", std::process::id()));
        let pkg = root.join("pkg2");
        let _ = std::fs::remove_dir_all(&pkg);
        std::fs::create_dir_all(pkg.join("a")).unwrap();
        std::fs::write(pkg.join("b.txt"), "x").unwrap();
        assert_eq!(build_root(&pkg), pkg);
    }
}
