use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use clipboardx_model::StorageError;
use hkdf::Hkdf;
use image::ImageFormat;
use rand::Rng;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

const BLOB_MAGIC: &[u8; 4] = b"CXB1";
const NONCE_LEN: usize = 24;
const THUMB_MAX_EDGE: u32 = 320;

/// Derived subkeys expanded from the 32-byte master key via HKDF-SHA256.
pub struct CryptoKeys {
    pub db_key_hex: Zeroizing<String>,
    pub blob_key: Zeroizing<[u8; 32]>,
}

impl CryptoKeys {
    /// Expands distinct domain-separated subkeys from a 32-byte master key.
    pub fn derive_from_master(master_key: &[u8]) -> Result<Self, StorageError> {
        let hk = Hkdf::<Sha256>::new(Some(b"clipboardx.hkdf.salt.v1"), master_key);

        let mut db_raw = Zeroizing::new([0u8; 32]);
        hk.expand(b"clipboardx.db.key.v1", db_raw.as_mut())
            .map_err(|err| StorageError::Crypto(format!("HKDF db key expand failed: {err}")))?;

        let mut blob_key = Zeroizing::new([0u8; 32]);
        hk.expand(b"clipboardx.blob.key.v1", blob_key.as_mut())
            .map_err(|err| StorageError::Crypto(format!("HKDF blob key expand failed: {err}")))?;

        let db_key_hex = Zeroizing::new(hex::encode(*db_raw));
        Ok(Self {
            db_key_hex,
            blob_key,
        })
    }
}

/// Computes lowercase hex-encoded SHA-256 digest of arbitrary bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Content-addressed encrypted blob store (`blobs/<2-hex-prefix>/<sha256>.enc`).
#[derive(Clone)]
pub struct BlobStore {
    root_dir: PathBuf,
    key: Zeroizing<[u8; 32]>,
}

impl BlobStore {
    pub fn new(root_dir: PathBuf, blob_key: Zeroizing<[u8; 32]>) -> Result<Self, StorageError> {
        fs::create_dir_all(&root_dir)
            .map_err(|err| StorageError::BlobIo(format!("create blob root failed: {err}")))?;
        Ok(Self {
            root_dir,
            key: blob_key,
        })
    }

    /// Encrypts and writes content by its SHA-256 hash, returning the content hash.
    pub fn put_bytes(&self, plaintext: &[u8]) -> Result<String, StorageError> {
        let hash = sha256_hex(plaintext);
        let path = self.blob_path(&hash)?;
        if path.exists() {
            return Ok(hash);
        }

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| StorageError::BlobIo(format!("create shard dir failed: {err}")))?;
        }

        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::rng().fill_bytes(&mut nonce_bytes);

        let cipher = XChaCha20Poly1305::new((&*self.key).into());
        let nonce = XNonce::from(nonce_bytes);
        let ciphertext = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: hash.as_bytes(),
                },
            )
            .map_err(|err| StorageError::Crypto(format!("blob encrypt failed: {err}")))?;

        let mut file_buf = Vec::with_capacity(BLOB_MAGIC.len() + NONCE_LEN + ciphertext.len());
        file_buf.extend_from_slice(BLOB_MAGIC);
        file_buf.extend_from_slice(&nonce_bytes);
        file_buf.extend_from_slice(&ciphertext);

        // Write atomically via temp file in the same directory to prevent torn blobs.
        let suffix = rand::random::<u64>();
        let tmp_path = path.with_extension(format!("{suffix:016x}.tmp"));
        fs::write(&tmp_path, &file_buf)
            .map_err(|err| StorageError::BlobIo(format!("write temp blob failed: {err}")))?;
        if let Err(err) = fs::rename(&tmp_path, &path) {
            let _ = fs::remove_file(&tmp_path);
            if err.kind() != std::io::ErrorKind::NotFound || !path.is_file() {
                return Err(StorageError::BlobIo(format!("rename blob failed: {err}")));
            }
        }

        Ok(hash)
    }

    /// Reads, authenticates, and decrypts a blob referenced by its SHA-256 hash.
    pub fn get_bytes(&self, hash: &str) -> Result<Vec<u8>, StorageError> {
        let path = self.blob_path(hash)?;
        let raw = fs::read(&path)
            .map_err(|err| StorageError::BlobIo(format!("read blob {hash} failed: {err}")))?;

        let header_len = BLOB_MAGIC.len() + NONCE_LEN;
        if raw.len() <= header_len || &raw[..BLOB_MAGIC.len()] != BLOB_MAGIC {
            return Err(StorageError::Crypto("invalid blob header".to_owned()));
        }

        let nonce = XNonce::try_from(&raw[BLOB_MAGIC.len()..header_len])
            .map_err(|_| StorageError::Crypto("invalid blob nonce length".to_owned()))?;
        let ciphertext = &raw[header_len..];

        let cipher = XChaCha20Poly1305::new((&*self.key).into());
        cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: ciphertext,
                    aad: hash.as_bytes(),
                },
            )
            .map_err(|err| StorageError::Crypto(format!("blob decrypt failed: {err}")))
    }

    /// Generates and stores an encrypted PNG thumbnail (max edge 320px) for image payloads.
    pub fn put_image_thumbnail(&self, png_bytes: &[u8]) -> Result<String, StorageError> {
        let decoded = image::load_from_memory(png_bytes)
            .map_err(|err| StorageError::BlobIo(format!("decode image for thumb failed: {err}")))?;
        let thumb = decoded.thumbnail(THUMB_MAX_EDGE, THUMB_MAX_EDGE);
        let mut out = Cursor::new(Vec::new());
        thumb
            .write_to(&mut out, ImageFormat::Png)
            .map_err(|err| StorageError::BlobIo(format!("encode thumb failed: {err}")))?;
        self.put_bytes(out.get_ref())
    }

    /// Deletes a blob file if it exists on disk.
    pub fn remove_if_exists(&self, hash: &str) -> Result<(), StorageError> {
        let path = self.blob_path(hash)?;
        if path.exists() {
            fs::remove_file(&path)
                .map_err(|err| StorageError::BlobIo(format!("remove blob failed: {err}")))?;
        }
        Ok(())
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// Returns the encrypted on-disk byte size of a specific CAS blob if present.
    pub fn blob_file_len(&self, hash: &str) -> u64 {
        self.blob_path(hash)
            .ok()
            .and_then(|p| fs::metadata(p).ok().map(|m| m.len()))
            .unwrap_or(0)
    }

    fn blob_path(&self, hash: &str) -> Result<PathBuf, StorageError> {
        if hash.len() < 4 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(StorageError::BlobIo("malformed content hash".to_owned()));
        }
        Ok(self.root_dir.join(&hash[..2]).join(format!("{hash}.enc")))
    }
}
