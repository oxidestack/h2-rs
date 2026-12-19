//! `org.h2.store.fs.encrypt.FileEncrypt` / `XTS` / `FilePathEncrypt`: the file encryption `MVStore.Builder.encryptionKey`
//! switches on.
//!
//! The file is a 4096-byte header (`"H2encrypt\n"`, then 8 bytes of salt, zero padded) followed by the logical file cut
//! into 4096-byte blocks, each encrypted on its own with XTS-AES: the single AES-128 key (PBKDF2-HMAC-SHA256 of the
//! UTF-16BE password with 10 iterations, 16 bytes) is used for the data and for the tweak, and the tweak of block `n`
//! is the AES encryption of `n` as 16 little-endian bytes. That is not IEEE 1619's XTS (two keys), so no XTS crate
//! reads it; the cipher itself is the `aes` crate's (MIT OR Apache-2.0), the key derivation `pbkdf2` + `hmac` + `sha2`.

use std::cell::Cell;
use std::fs::File;
use std::io::{Error, ErrorKind};
use std::os::unix::fs::FileExt;

use aes::Aes128;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};

/// `FileEncrypt.BLOCK_SIZE` (also the header length).
pub const BLOCK_SIZE: usize = 4096;
const HEADER: &[u8] = b"H2encrypt\n";
const SALT_LENGTH: usize = 8;
const HASH_ITERATIONS: u32 = 10;
const CIPHER_BLOCK: usize = 16;

/// `XTS`.
struct Xts {
    cipher: Aes128,
}

impl Xts {
    fn init_tweak(&self, mut id: u64) -> [u8; CIPHER_BLOCK] {
        let mut tweak = [0u8; CIPHER_BLOCK];
        for b in tweak.iter_mut() {
            *b = (id & 0xff) as u8;
            id >>= 8;
        }
        self.cipher.encrypt_block(GenericArray::from_mut_slice(&mut tweak));
        tweak
    }

    fn update_tweak(tweak: &mut [u8; CIPHER_BLOCK]) {
        let (mut ci, mut co) = (0u8, 0u8);
        for b in tweak.iter_mut() {
            co = (*b >> 7) & 1;
            *b = (((*b as u16) << 1) as u8).wrapping_add(ci);
            ci = co;
        }
        if co != 0 {
            tweak[0] ^= 0x87;
        }
    }

    /// `XTS.encrypt` / `decrypt` of one whole block of `data` (a multiple of 16 bytes: the file's blocks always are).
    fn crypt(&self, id: u64, data: &mut [u8], encrypt: bool) {
        let mut tweak = self.init_tweak(id);
        for (i, chunk) in data.chunks_exact_mut(CIPHER_BLOCK).enumerate() {
            if i > 0 {
                Self::update_tweak(&mut tweak);
            }
            for (c, t) in chunk.iter_mut().zip(tweak.iter()) {
                *c ^= t;
            }
            let block = GenericArray::from_mut_slice(chunk);
            if encrypt {
                self.cipher.encrypt_block(block);
            } else {
                self.cipher.decrypt_block(block);
            }
            for (c, t) in chunk.iter_mut().zip(tweak.iter()) {
                *c ^= t;
            }
        }
    }
}

/// `FilePathEncrypt.getPasswordBytes`: the password as UTF-16BE.
pub fn password_bytes(password: &[u16]) -> Vec<u8> {
    password.iter().flat_map(|c| c.to_be_bytes()).collect()
}

/// A file read and written through `FileEncrypt`: logical positions and sizes, as the store sees them.
pub struct EncryptedFile {
    base: File,
    xts: Xts,
    size: Cell<i64>,
}

impl EncryptedFile {
    /// `FileEncrypt.createXTS`: reads the salt of an existing file, or writes the header of a new one.
    pub fn open(base: File, password: &[u8]) -> std::io::Result<Self> {
        let sz = base.metadata()?.len() as i64 - BLOCK_SIZE as i64;
        let existing = sz >= 0;
        let mut salt = [0u8; SALT_LENGTH];
        if existing {
            base.read_exact_at(&mut salt, HEADER.len() as u64)?;
        } else {
            let mut header = vec![0u8; BLOCK_SIZE];
            header[..HEADER.len()].copy_from_slice(HEADER);
            crate::util::random::fill(&mut salt);
            header[HEADER.len()..HEADER.len() + SALT_LENGTH].copy_from_slice(&salt);
            base.write_all_at(&header, 0)?;
        }
        let mut key = [0u8; 16];
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password, &salt, HASH_ITERATIONS, &mut key);
        let cipher = Aes128::new(GenericArray::from_slice(&key));
        let mut size = sz.max(0);
        if existing && size & (BLOCK_SIZE as i64 - 1) != 0 {
            size -= BLOCK_SIZE as i64;
        }
        Ok(EncryptedFile { base, xts: Xts { cipher }, size: Cell::new(size) })
    }

    pub fn base(&self) -> &File {
        &self.base
    }

    pub fn size(&self) -> i64 {
        self.size.get()
    }

    /// `FileEncrypt.readInternal`: whole blocks at a block-aligned position.
    fn read_internal(&self, buf: &mut [u8], pos: i64) -> std::io::Result<()> {
        self.base.read_exact_at(buf, pos as u64 + BLOCK_SIZE as u64)?;
        let mut block = pos as u64 / BLOCK_SIZE as u64;
        for chunk in buf.chunks_exact_mut(BLOCK_SIZE) {
            self.xts.crypt(block, chunk, false);
            block += 1;
        }
        Ok(())
    }

    fn write_internal(&self, data: &[u8], pos: i64) -> std::io::Result<()> {
        let mut crypt = data.to_vec();
        let mut block = pos as u64 / BLOCK_SIZE as u64;
        for chunk in crypt.chunks_exact_mut(BLOCK_SIZE) {
            self.xts.crypt(block, chunk, true);
            block += 1;
        }
        self.base.write_all_at(&crypt, pos as u64 + BLOCK_SIZE as u64)
    }

    /// `FileEncrypt.read`: fills `buf` from the logical position `pos` (an error when it reaches past the end).
    pub fn read_exact_at(&self, buf: &mut [u8], pos: u64) -> std::io::Result<()> {
        let (pos, len) = (pos as i64, buf.len() as i64);
        if len == 0 {
            return Ok(());
        }
        if pos + len > self.size.get() {
            return Err(Error::from(ErrorKind::UnexpectedEof));
        }
        let bs = BLOCK_SIZE as i64;
        if pos & (bs - 1) != 0 || len & (bs - 1) != 0 {
            let p = pos / bs * bs;
            let offset = (pos - p) as usize;
            let l = ((len + offset as i64 + bs - 1) / bs * bs) as usize;
            let mut temp = vec![0u8; l];
            self.read_internal(&mut temp, p)?;
            buf.copy_from_slice(&temp[offset..offset + len as usize]);
            return Ok(());
        }
        self.read_internal(buf, pos)
    }

    /// `FileEncrypt.write`.
    pub fn write_all_at(&self, data: &[u8], pos: u64) -> std::io::Result<()> {
        let (pos, len) = (pos as i64, data.len() as i64);
        let bs = BLOCK_SIZE as i64;
        if pos & (bs - 1) != 0 || len & (bs - 1) != 0 {
            let p = pos / bs * bs;
            let offset = (pos - p) as usize;
            let l = ((len + offset as i64 + bs - 1) / bs * bs) as usize;
            let mut temp = vec![0u8; l];
            let available = (self.size.get() - p + bs - 1) / bs * bs;
            let read_len = (l as i64).min(available);
            if read_len > 0 {
                self.read_internal(&mut temp[..read_len as usize], p)?;
            }
            temp[offset..offset + len as usize].copy_from_slice(data);
            self.write_internal(&temp, p)?;
            self.size.set(self.size.get().max(pos + len));
            let plus = (self.size.get() & (bs - 1)) as usize;
            if plus > 0 {
                self.base.write_all_at(&vec![0u8; plus], p as u64 + BLOCK_SIZE as u64 + l as u64)?;
            }
            return Ok(());
        }
        self.write_internal(data, pos)?;
        self.size.set(self.size.get().max(pos + len));
        Ok(())
    }

    /// `FileEncrypt.implTruncate`.
    pub fn set_len(&self, new_size: u64) -> std::io::Result<()> {
        let new_size = new_size as i64;
        if new_size > self.size.get() {
            return Ok(());
        }
        let offset = new_size & (BLOCK_SIZE as i64 - 1);
        let extra = if offset > 0 { 2 * BLOCK_SIZE as i64 } else { BLOCK_SIZE as i64 };
        self.base.set_len((new_size + extra) as u64)?;
        self.size.set(new_size);
        Ok(())
    }

    pub fn sync_all(&self) -> std::io::Result<()> {
        self.base.sync_all()
    }
}
