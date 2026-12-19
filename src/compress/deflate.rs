//! `org.h2.compress.CompressDeflate`: zlib streams (`java.util.zip.Deflater` with its default wrapper).
//! Compression runs on stock zlib (flate2's `zlib` backend, libz-sys) at the default level, so the bytes equal the
//! JDK's `Deflater` output (miniz_oxide and zlib-rs compress differently).

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;

use super::Compressor;
use crate::mv_error;
use crate::mvstore::error::Result;

/// `ErrorCode.COMPRESSION_ERROR`.
const COMPRESSION_ERROR: i32 = 90104;

#[derive(Default)]
pub struct CompressDeflate;

impl Compressor for CompressDeflate {
    fn compress(&mut self, input: &[u8], out: &mut [u8], out_pos: usize) -> usize {
        let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
        e.write_all(input).expect("in-memory write");
        let bytes = e.finish().expect("in-memory write");
        let n = bytes.len().min(out.len() - out_pos);
        out[out_pos..out_pos + n].copy_from_slice(&bytes[..n]);
        out_pos + n
    }

    fn expand(&mut self, input: &[u8], out: &mut [u8]) -> Result<()> {
        let mut d = ZlibDecoder::new(input);
        let mut got = Vec::with_capacity(out.len());
        d.read_to_end(&mut got).map_err(|e| mv_error!(COMPRESSION_ERROR, "{0}", e))?;
        if got.len() < out.len() {
            return Err(mv_error!(COMPRESSION_ERROR, "{0} {1}", got.len(), out.len()));
        }
        out.copy_from_slice(&got[..out.len()]);
        Ok(())
    }
}
