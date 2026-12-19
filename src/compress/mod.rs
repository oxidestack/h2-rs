//! `org.h2.compress`: the page compressors MVStore uses (`CompressLZF` for level 1, `CompressDeflate` above).

mod deflate;
mod lzf;

pub use deflate::CompressDeflate;
pub use lzf::CompressLZF;

use crate::mvstore::error::Result;

/// `org.h2.compress.Compressor`.
pub trait Compressor {
    /// Compresses `input` into `out` starting at `out_pos`; returns the end position in `out`.
    /// `out` must hold at least `2 * input.len()` bytes past `out_pos`, as H2 allocates.
    fn compress(&mut self, input: &[u8], out: &mut [u8], out_pos: usize) -> usize;

    /// Expands `input` into exactly `out.len()` bytes.
    fn expand(&mut self, input: &[u8], out: &mut [u8]) -> Result<()>;
}
