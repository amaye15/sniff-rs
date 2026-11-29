
use super::*;
use std::io::{Read, Seek, SeekFrom};

const ZIP_EOCD_SIG: [u8; 4] = [0x50, 0x4B, 0x05, 0x06];
const ZIP_CENTRAL_DIR_SIG: [u8; 4] = [0x50, 0x4B, 0x01, 0x02];
const ZIP_LOCAL_HEADER_SIG: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];
const ZIP_LOCAL_HEADER_SIZE: usize = 30;
const ZIP64_EOCD_SIG: [u8; 4] = [0x50, 0x4B, 0x06, 0x06];
const ZIP64_LOCATOR_SIG: [u8; 4] = [0x50, 0x4B, 0x06, 0x07];
const ZIP64_EXTRA_ID: u16 = 0x0001;

fn zip_read_u16(data: &[u8], pos: usize) -> Result<u16> {
    let b = data
        .get(pos..pos + 2)
        .context("unexpected end of zip data")?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn zip_read_u32(data: &[u8], pos: usize) -> Result<u32> {
    let b = data
        .get(pos..pos + 4)
        .context("unexpected end of zip data")?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn zip_read_u64(data: &[u8], pos: usize) -> Result<u64> {
    let b = data
        .get(pos..pos + 8)
        .context("unexpected end of zip data")?;
    Ok(u64::from_le_bytes(b.try_into().expect("8 bytes")))
}

/// An entry's Zip64 extended-information extra field (APPNOTE 4.5.3,
/// header ID 0x0001) holds a 64-bit value for each of the uncompressed
/// size, compressed size, and local-header offset whose 32-bit
/// central-directory field is the 0xFFFFFFFF sentinel - only those,
/// in that fixed order. A sentinel with no matching value in the extra
/// field is a malformed archive, not a 4 GiB entry.
fn apply_zip64_extra(
    extra: &[u8],
    uncompressed: &mut u64,
    compressed: &mut u64,
    offset: &mut u64,
) -> Result<()> {
    let needs = [*uncompressed, *compressed, *offset].contains(&0xFFFF_FFFF);
    if !needs {
        return Ok(());
    }
    let mut pos = 0;
    while pos + 4 <= extra.len() {
        let id = zip_read_u16(extra, pos)?;
        let len = zip_read_u16(extra, pos + 2)? as usize;
        let body = extra
            .get(pos + 4..pos + 4 + len)
            .context("truncated zip extra field")?;
        if id == ZIP64_EXTRA_ID {
            let mut at = 0;
            for field in [uncompressed, compressed, offset] {
                if *field == 0xFFFF_FFFF {
                    *field = zip_read_u64(body, at)
                        .context("zip64 extra field is missing a 64-bit value")?;
                    at += 8;
                }
            }
            return Ok(());
        }
        pos += 4 + len;
    }
    bail!("zip entry has a 0xFFFFFFFF size/offset but no zip64 extra field")
}

pub(crate) struct ZipEntry {
    pub(crate) name: String,
    local_header_offset: u64,
    compressed_size: u64,
    uncompressed_size: u64,
    method: u16,
    pub(crate) crc32: u32,
}

/// A real on-disk file, read from lazily via `Seek` rather than one
/// whole-archive `Vec<u8>` held for the archive's own lifetime - the
/// central directory (proportional to entry *count*, not entry
/// *content*) and the EOCD record's own bounded tail scan are the
/// only two things ever read eagerly; each entry's compressed bytes
/// are read fresh, on demand, only when `read` is actually called for
/// that entry. A `.npz` holding thousands of large arrays, or an
/// `.xlsx` with a genuinely huge sheet, no longer needs its entire
/// compressed archive resident in memory just to read one part of it.
pub(crate) struct ZipArchive {
    file: fs::File,
    pub(crate) entries: Vec<ZipEntry>,
    // Built once in `open`, used by `read` for an O(1) lookup instead
    // of a linear scan over `entries` - see `read`'s own doc comment
    // for the real bug this fixes.
    name_index: HashMap<String, usize, FxBuildHasher>,
}

impl ZipArchive {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let mut file = fs::File::open(path).with_context(|| format!("failed to read {path:?}"))?;
        let file_len = file
            .metadata()
            .with_context(|| format!("failed to read metadata for {path:?}"))?
            .len();

        // The end-of-central-directory record's signature must be
        // searched for backward from the end of the file, since it's
        // followed by a variable-length (0-65,535 byte) archive
        // comment - but that search only ever needs the file's own
        // trailing 22 + 65,535 bytes at most, never the whole archive.
        let tail_len = (22u64 + 65_535).min(file_len);
        let tail_start = file_len - tail_len;
        file.seek(SeekFrom::Start(tail_start))
            .with_context(|| format!("failed seeking into {path:?}"))?;
        let mut tail = vec![0u8; tail_len as usize];
        file.read_exact(&mut tail)
            .with_context(|| format!("failed reading {path:?}"))?;
        let eocd_pos = Self::find_eocd(&tail)?;

        let mut entry_count = u64::from(zip_read_u16(&tail, eocd_pos + 10)?);
        let mut central_dir_size = u64::from(zip_read_u32(&tail, eocd_pos + 12)?);
        let mut central_dir_offset = u64::from(zip_read_u32(&tail, eocd_pos + 16)?);
        // Zip64 (APPNOTE 4.3.14-4.3.15): a 20-byte locator sits right
        // before the classic EOCD and points at a Zip64 EOCD record
        // carrying the real 64-bit entry count, directory size, and
        // directory offset. Writers emit it when a classic field
        // overflows (the 0xFFFF/0xFFFFFFFF sentinels), and some emit
        // it unconditionally - when present it's authoritative.
        if eocd_pos >= 20 && tail[eocd_pos - 20..eocd_pos - 16] == ZIP64_LOCATOR_SIG {
            let record_offset = zip_read_u64(&tail, eocd_pos - 12)?;
            file.seek(SeekFrom::Start(record_offset))
                .with_context(|| format!("failed seeking into {path:?}"))?;
            let mut record = [0u8; 56];
            file.read_exact(&mut record)
                .context("truncated zip64 end of central directory record")?;
            if record[0..4] != ZIP64_EOCD_SIG {
                bail!("invalid zip64 end of central directory record signature");
            }
            entry_count = zip_read_u64(&record, 32)?;
            central_dir_size = zip_read_u64(&record, 40)?;
            central_dir_offset = zip_read_u64(&record, 48)?;
        } else if central_dir_offset == 0xFFFF_FFFF
            || central_dir_size == 0xFFFF_FFFF
            || entry_count == 0xFFFF
        {
            bail!("zip archive needs zip64 records but has no zip64 locator");
        }
        if central_dir_offset
            .checked_add(central_dir_size)
            .is_none_or(|end| end > file_len)
        {
            bail!("zip central directory runs past the end of the file");
        }

        // Reads exactly the central directory's own declared size,
        // wherever it lives in the file - proportional to how many
        // entries the archive has, never to how large their
        // compressed content is.
        file.seek(SeekFrom::Start(central_dir_offset))
            .with_context(|| format!("failed seeking into {path:?}"))?;
        let mut central_dir = vec![0u8; central_dir_size as usize];
        file.read_exact(&mut central_dir)
            .context("truncated zip central directory")?;

        // Each central-directory record is at least 46 bytes, so the
        // directory's own size bounds a sane capacity even when a
        // corrupt count claims billions of entries.
        let mut entries = Vec::with_capacity((entry_count as usize).min(central_dir.len() / 46));
        let mut pos = 0usize;
        for _ in 0..entry_count {
            let sig = central_dir
                .get(pos..pos + 4)
                .context("truncated zip central directory")?;
            if sig != ZIP_CENTRAL_DIR_SIG {
                bail!("invalid zip central directory entry signature");
            }
            let method = zip_read_u16(&central_dir, pos + 10)?;
            let crc32 = zip_read_u32(&central_dir, pos + 16)?;
            let mut compressed_size = u64::from(zip_read_u32(&central_dir, pos + 20)?);
            let mut uncompressed_size = u64::from(zip_read_u32(&central_dir, pos + 24)?);
            let name_len = zip_read_u16(&central_dir, pos + 28)? as usize;
            let extra_len = zip_read_u16(&central_dir, pos + 30)? as usize;
            let comment_len = zip_read_u16(&central_dir, pos + 32)? as usize;
            let mut local_header_offset = u64::from(zip_read_u32(&central_dir, pos + 42)?);
            let name_start = pos + 46;
            let name_bytes = central_dir
                .get(name_start..name_start + name_len)
                .context("truncated zip entry name")?;
            let extra = central_dir
                .get(name_start + name_len..name_start + name_len + extra_len)
                .context("truncated zip entry extra field")?;
            apply_zip64_extra(
                extra,
                &mut uncompressed_size,
                &mut compressed_size,
                &mut local_header_offset,
            )?;
            entries.push(ZipEntry {
                name: String::from_utf8_lossy(name_bytes).into_owned(),
                local_header_offset,
                compressed_size,
                uncompressed_size,
                method,
                crc32,
            });
            pos = name_start + name_len + extra_len + comment_len;
        }

        let name_index = entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.name.clone(), i))
            .collect();
        Ok(ZipArchive {
            file,
            entries,
            name_index,
        })
    }

    /// The end-of-central-directory record's signature must be searched
    /// for backward from the end of the file, since it's followed by a
    /// variable-length (0-65,535 byte) archive comment. `data` here is
    /// only ever the bounded tail buffer `open` already read, never the
    /// whole archive.
    fn find_eocd(data: &[u8]) -> Result<usize> {
        if data.len() < 22 {
            bail!("not a valid zip archive: too short");
        }
        (0..=data.len() - 22)
            .rev()
            .find(|&pos| data[pos..pos + 4] == ZIP_EOCD_SIG)
            .context("not a valid zip archive: end of central directory record not found")
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.name.as_str())
    }

    /// A real, if smaller-scale, sibling of `json_support::Map::
    /// insert`'s own O(tables^2) rendering bug: this used to find an
    /// entry via `entries.iter().find(...)`, a linear scan over every
    /// entry in the archive, on *every* call. Fine for `.xlsx`/`.ods`/
    /// `.xlsb` (a handful of fixed, known part names looked up once
    /// each), but `.npz` calls this once per array in the archive -
    /// and a real `.npz` file can hold thousands of named arrays
    /// (per-layer model weights, many dataset splits/features), so
    /// this was genuinely O(archives entries^2) for that format.
    /// `name_index` (built once in `open`) resolves this to one O(1)
    /// lookup per call instead. `&mut self` now, not `&self` - reading
    /// an entry's compressed bytes means seeking this archive's own
    /// shared `File` handle, which needs a mutable borrow the same way
    /// any other `Read`/`Seek` call would.
    ///
    /// `#[allow(dead_code)]`: the `.xlsx`/`.xlsb` readers and this
    /// module's own tests still use this whole-buffer form, but a
    /// bare `--features npy` build (whose only zip consumer, `.npz`,
    /// now takes the streaming `read_to_temp` path) has no caller
    /// left for it.
    #[allow(dead_code)]
    pub(crate) fn read(&mut self, name: &str) -> Result<Vec<u8>> {
        let entry = self
            .name_index
            .get(name)
            .map(|&i| &self.entries[i])
            .ok_or_else(|| anyhow!("zip archive has no entry named '{name}'"))?;

        self.file
            .seek(SeekFrom::Start(entry.local_header_offset))
            .context("failed seeking to a zip local file header")?;
        let mut header = [0u8; ZIP_LOCAL_HEADER_SIZE];
        self.file
            .read_exact(&mut header)
            .context("truncated zip local header")?;
        let sig = &header[0..4];
        if sig != ZIP_LOCAL_HEADER_SIG {
            bail!(
                "invalid zip local file header signature for '{}'",
                entry.name
            );
        }
        let name_len = zip_read_u16(&header, 26)? as usize;
        let extra_len = zip_read_u16(&header, 28)? as usize;
        self.file
            .seek(SeekFrom::Current((name_len + extra_len) as i64))
            .context("failed seeking past a zip entry's name/extra fields")?;
        let mut compressed = Vec::new();
        (&mut self.file)
            .take(entry.compressed_size)
            .read_to_end(&mut compressed)
            .with_context(|| format!("truncated zip entry data for '{}'", entry.name))?;
        if compressed.len() as u64 != entry.compressed_size {
            bail!("truncated zip entry data for '{}'", entry.name);
        }

        let decompressed = match entry.method {
            0 => compressed,
            8 => inflate(&compressed[..])
                .with_context(|| format!("failed to inflate zip entry '{}'", entry.name))?,
            other => bail!(
                "unsupported zip compression method {other} for '{}' - only stored (0) and deflate (8) are supported",
                entry.name
            ),
        };
        if decompressed.len() as u64 != entry.uncompressed_size {
            bail!(
                "zip entry '{}' decompressed to {} bytes, expected {}",
                entry.name,
                decompressed.len(),
                entry.uncompressed_size
            );
        }
        if crc32(&decompressed) != entry.crc32 {
            bail!(
                "zip CRC32 checksum mismatch for '{}' - the file is corrupt or truncated",
                entry.name
            );
        }
        Ok(decompressed)
    }

    /// Like `read`, but streams the entry's decompressed bytes into a
    /// temporary file instead of returning one resident `Vec<u8>` -
    /// peak memory stays bounded by the DEFLATE sliding window
    /// (`GzipStreamSink`, ~128 KiB) plus a small read buffer,
    /// regardless of the entry's uncompressed size. The CRC-32 and
    /// uncompressed length are verified incrementally against the
    /// entry's central-directory record, exactly as `read` checks
    /// them over a whole buffer. The returned `TempFile` is rewound
    /// to its start, ready to `Read`.
    ///
    pub(crate) fn read_to_temp(&mut self, name: &str) -> Result<TempFile> {
        let (
            method,
            compressed_size,
            uncompressed_size,
            crc_expected,
            local_header_offset,
            entry_name,
        ) = {
            let entry = self
                .name_index
                .get(name)
                .map(|&i| &self.entries[i])
                .ok_or_else(|| anyhow!("zip archive has no entry named '{name}'"))?;
            (
                entry.method,
                entry.compressed_size,
                entry.uncompressed_size,
                entry.crc32,
                entry.local_header_offset,
                entry.name.clone(),
            )
        };

        self.file
            .seek(SeekFrom::Start(local_header_offset))
            .context("failed seeking to a zip local file header")?;
        let mut header = [0u8; ZIP_LOCAL_HEADER_SIZE];
        self.file
            .read_exact(&mut header)
            .context("truncated zip local header")?;
        if header[0..4] != ZIP_LOCAL_HEADER_SIG {
            bail!("invalid zip local file header signature for '{entry_name}'");
        }
        let name_len = zip_read_u16(&header, 26)? as usize;
        let extra_len = zip_read_u16(&header, 28)? as usize;
        self.file
            .seek(SeekFrom::Current((name_len + extra_len) as i64))
            .context("failed seeking past a zip entry's name/extra fields")?;

        let mut tmp = TempFile::new()?;
        let data = std::io::BufReader::new((&mut self.file).take(compressed_size));

        let (crc_got, len_got) = match method {
            0 => {
                let mut data = data;
                let mut crc = Crc32Incremental::new();
                let mut written: u64 = 0;
                let mut buf = [0u8; 64 * 1024];
                loop {
                    let n = data
                        .read(&mut buf)
                        .with_context(|| format!("truncated zip entry data for '{entry_name}'"))?;
                    if n == 0 {
                        break;
                    }
                    crc.update(&buf[..n]);
                    std::io::Write::write_all(&mut tmp, &buf[..n])
                        .context("failed writing decompressed zip data to a temp file")?;
                    written += n as u64;
                }
                (crc.finish(), written)
            }
            8 => {
                let mut sink = GzipStreamSink::new(&mut tmp);
                inflate_to(data, &mut sink)
                    .with_context(|| format!("failed to inflate zip entry '{entry_name}'"))?;
                sink.finish()?
            }
            other => bail!(
                "unsupported zip compression method {other} for '{entry_name}' - only stored (0) and deflate (8) are supported"
            ),
        };

        if len_got != uncompressed_size {
            bail!(
                "zip entry '{entry_name}' decompressed to {len_got} bytes, expected {uncompressed_size}"
            );
        }
        if crc_got != crc_expected {
            bail!(
                "zip CRC32 checksum mismatch for '{entry_name}' - the file is corrupt or truncated"
            );
        }

        tmp.as_file_mut()
            .seek(SeekFrom::Start(0))
            .context("failed rewinding a decompressed zip temp file")?;
        Ok(tmp)
    }
}
