//! `org.h2.mvstore.MVStoreTool`: `compact` (copy the live pages of a store into a new file) and `rollback` (copy the
//! chunks up to a version into `<file>.temp`). `dump`, `info` and `repair` are the tool's text output and stay out.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::chunk::Chunk;
use super::error::Result;
use super::store::{BLOCK_SIZE, MvStore, StoreConfig};
use super::types::DataType;

/// `Constants.SUFFIX_MV_STORE_TEMP_FILE` (".tempFile").
pub const SUFFIX_MV_STORE_TEMP_FILE: &str = ".tempFile";
/// `Constants.SUFFIX_MV_STORE_NEW_FILE` (".newFile").
pub const SUFFIX_MV_STORE_NEW_FILE: &str = ".newFile";

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// `MVStoreTool.compact(fileName, compress)`: compacts the file in place, through `<file>.tempFile`. Maps are read
/// with `ObjectDataType` (H2 reads every map with its generic data type; see [`compact_with_types`]).
pub fn compact_in_place(file_name: &Path, compress: bool) -> Result<()> {
    compact_in_place_with_types(file_name, compress, &HashMap::new())
}

/// [`compact_in_place`] with the key and value types of the maps by name; a map not listed is read as
/// `ObjectDataType` maps.
pub fn compact_in_place_with_types(
    file_name: &Path,
    compress: bool,
    types: &HashMap<String, (DataType, DataType)>,
) -> Result<()> {
    let temp = with_suffix(file_name, SUFFIX_MV_STORE_TEMP_FILE);
    let _ = std::fs::remove_file(&temp);
    compact_with_types(file_name, &temp, compress, types)?;
    move_atomic_replace(&temp, file_name)
}

/// `MVStoreTool.compact(sourceFileName, targetFileName, compress)`: copies all live pages of the source store into a
/// new store file. H2 copies pages as raw bytes through its `GenericDataType`; this port decodes them, so every map
/// is read as `ObjectDataType` unless [`compact_with_types`] names its types.
pub fn compact(source: &Path, target: &Path, compress: bool) -> Result<()> {
    compact_with_types(source, target, compress, &HashMap::new())
}

/// [`compact`] with the key and value types of the maps by name (maps not listed: `ObjectDataType`).
pub fn compact_with_types(
    source: &Path,
    target: &Path,
    compress: bool,
    types: &HashMap<String, (DataType, DataType)>,
) -> Result<()> {
    let source_store = MvStore::open_with(source, StoreConfig { read_only: true, ..StoreConfig::default() })?;
    let _ = std::fs::remove_file(target);
    let config = StoreConfig { compression_level: if compress { 1 } else { 0 }, ..StoreConfig::default() };
    let result = (|| {
        let mut target_store = MvStore::open_with(target, config)?;
        let mut all = HashMap::new();
        for name in source_store.map_names()? {
            all.insert(name.clone(), types.get(&name).cloned().unwrap_or((DataType::Object, DataType::Object)));
        }
        let copied = source_store.copy_compacted_into(&mut target_store, &all);
        let closed = target_store.close();
        copied.and(closed)
    })();
    let _ = source_store.close();
    result
}

/// `MVStoreTool.moveAtomicReplace`: renames, replacing an existing file.
pub fn move_atomic_replace(source: &Path, destination: &Path) -> Result<()> {
    if std::fs::rename(source, destination).is_ok() {
        return Ok(());
    }
    let new_name = with_suffix(destination, SUFFIX_MV_STORE_NEW_FILE);
    let _ = std::fs::remove_file(&new_name);
    let io = |e: std::io::Error| {
        super::error::MvStoreError::io(
            super::error::ERROR_WRITING_FAILED,
            "Writing to {0} failed",
            &[&destination.display()],
            e,
        )
    };
    std::fs::rename(source, &new_name).map_err(io)?;
    let _ = std::fs::remove_file(destination);
    std::fs::rename(&new_name, destination).map_err(io)
}

/// `MVStoreTool.rollback(fileName, targetVersion, writer)`: copies the file headers and every chunk whose version is
/// at most `target_version` to `<file>.temp` (at the same offsets) and the newest of them once more at the end of
/// the file's length. Returns the version rolled back to (-1 if there is none); problems go to `log`.
pub fn rollback(file_name: &Path, target_version: i64, log: &mut dyn Write) -> i64 {
    let mut newest_version = -1;
    if !file_name.exists() {
        let _ = writeln!(log, "File not found: {}", file_name.display());
        return newest_version;
    }
    let temp = with_suffix(file_name, ".temp");
    if let Err(e) = rollback_into(file_name, &temp, target_version, &mut newest_version) {
        let _ = writeln!(log, "ERROR: {e}");
    }
    newest_version
}

fn read_fully(file: &mut std::fs::File, pos: u64, buf: &mut [u8]) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(pos))?;
    file.read_exact(buf)
}

fn write_at(file: &mut std::fs::File, pos: u64, buf: &[u8]) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(pos))?;
    file.write_all(buf)
}

fn rollback_into(file_name: &Path, temp: &Path, target_version: i64, newest_version: &mut i64) -> std::io::Result<()> {
    let block_size = BLOCK_SIZE as u64;
    let mut file = OpenOptions::new().read(true).open(file_name)?;
    let _ = std::fs::remove_file(temp);
    let mut target = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(temp)?;
    let file_size = file.metadata()?.len();
    let mut buffer = vec![0u8; 4096];
    let mut newest_chunk: Option<Chunk> = None;
    let mut pos = 0u64;
    while pos < file_size {
        read_fully(&mut file, pos, &mut buffer)?;
        let header_type = buffer[0];
        if header_type == b'H' {
            write_at(&mut target, pos, &buffer)?;
            pos += block_size;
            continue;
        }
        if header_type != b'c' {
            pos += block_size;
            continue;
        }
        let chunk = match Chunk::read_chunk_header(&buffer).and_then(|(text, _)| Chunk::from_string(&text)) {
            Ok(c) => c,
            Err(_) => {
                pos += block_size;
                continue;
            }
        };
        if chunk.len <= 0 {
            // not a chunk
            pos += block_size;
            continue;
        }
        let length = chunk.len as u64 * block_size;
        let mut bytes = vec![0u8; length as usize];
        read_fully(&mut file, pos, &mut bytes)?;
        if chunk.version > target_version {
            // newer than the requested version
            pos += length;
            continue;
        }
        write_at(&mut target, pos, &bytes)?;
        if newest_chunk.as_ref().is_none_or(|n| chunk.version > n.version) {
            *newest_version = chunk.version;
            newest_chunk = Some(chunk);
        }
        pos += length;
    }
    // H2 dereferences the newest chunk here and fails with a NullPointerException when there is none
    if let Some(newest) = newest_chunk {
        let mut bytes = vec![0u8; newest.len as usize * BLOCK_SIZE as usize];
        read_fully(&mut file, newest.block as u64 * block_size, &mut bytes)?;
        write_at(&mut target, file_size, &bytes)?;
    }
    Ok(())
}
