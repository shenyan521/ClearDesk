//! ClearDesk modification: persistent successful icons, stored as BMP V4 + identity metadata.
//! No native handles are serialized. A failed extraction/write never replaces the last image.
use std::io::{self, Read, Write};
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct StoredIcon {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl StoredIcon {
    pub fn valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.width <= 1024
            && self.height <= 1024
            && self.bgra.len() == self.width as usize * self.height as usize * 4
            && self.bgra.as_chunks::<4>().0.iter().any(|p| p[3] != 0)
    }
}

#[derive(Clone)]
pub struct IconStore {
    dir: PathBuf,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Identity {
    version: u32,
    key: String,
    requested_px: u32,
}

impl IconStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self, key: &str, px: u32) -> PathBuf {
        // Stable file-name hash only; embedded identity is also checked when reading.
        let hash = key
            .bytes()
            .chain(px.to_le_bytes())
            .fold(0xcbf29ce484222325u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
            });
        self.dir.join(format!("{hash:016x}.bmp"))
    }

    pub fn load(&self, key: &str, px: u32) -> io::Result<Option<StoredIcon>> {
        let mut f = match std::fs::File::open(self.path(key, px)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut data = Vec::new();
        Read::by_ref(&mut f)
            .take(4 * 1024 * 1024 + 65536)
            .read_to_end(&mut data)?;
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid cached icon BMP");
        if data.len() < 122 || &data[..2] != b"BM" {
            return Err(invalid());
        }
        let word = |at| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        if word(10) != 122 || word(14) != 108 || word(30) != 3 {
            return Err(invalid());
        }
        let width = word(18);
        let height = (word(22) as i32)
            .checked_neg()
            .and_then(|h| u32::try_from(h).ok())
            .ok_or_else(invalid)?;
        if width == 0 || height == 0 || width > 1024 || height > 1024 {
            return Err(invalid());
        }
        let end = 122 + width as usize * height as usize * 4;
        if end > data.len() {
            return Err(invalid());
        }
        let meta: Identity = serde_json::from_slice(&data[end..]).map_err(|_| invalid())?;
        if meta.version != 1 || meta.key != key || meta.requested_px != px {
            return Ok(None);
        }
        let image = StoredIcon {
            width,
            height,
            bgra: data[122..end].to_vec(),
        };
        if !image.bgra.as_chunks::<4>().0.iter().any(|p| p[3] != 0) {
            return Err(invalid());
        }
        Ok(Some(image))
    }

    pub fn save(&self, key: &str, px: u32, image: &StoredIcon) -> io::Result<()> {
        if !image.valid() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "empty or invalid icon",
            ));
        }
        let metadata = serde_json::to_vec(&Identity {
            version: 1,
            key: key.into(),
            requested_px: px,
        })?;
        let mut header = [0u8; 122];
        header[..2].copy_from_slice(b"BM");
        let mut word = |at: usize, n: u32| header[at..at + 4].copy_from_slice(&n.to_le_bytes());
        word(2, (122 + image.bgra.len() + metadata.len()) as u32);
        word(10, 122);
        word(14, 108);
        word(18, image.width);
        word(22, (-(image.height as i32)) as u32);
        word(26, 1 | (32 << 16));
        word(30, 3);
        word(34, image.bgra.len() as u32);
        word(54, 0x00ff0000);
        word(58, 0x0000ff00);
        word(62, 0x000000ff);
        word(66, 0xff000000);
        word(70, 0x73524742); // sRGB.
        std::fs::create_dir_all(&self.dir)?;
        let dest = self.path(key, px);
        let temp = dest.with_extension(format!(
            "{}.{}.tmp",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let result = (|| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)?;
            file.write_all(&header)?;
            file.write_all(&image.bgra)?;
            file.write_all(&metadata)?;
            file.sync_all()?;
            drop(file);
            // std::fs::rename replaces the destination atomically on Windows and Unix.
            std::fs::rename(&temp, &dest)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn successful_image_survives_reopen_and_rejected_replacement() {
        let dir = std::env::temp_dir().join(format!("cleardesk-icons-{}", uuid::Uuid::new_v4()));
        let store = IconStore::new(dir.clone());
        let white = StoredIcon {
            width: 2,
            height: 1,
            bgra: vec![255; 8],
        };
        store.save("file:中文.lnk:1#a", 48, &white).unwrap();
        assert_eq!(
            IconStore::new(dir.clone())
                .load("file:中文.lnk:1#a", 48)
                .unwrap()
                .unwrap()
                .bgra,
            white.bgra
        );
        assert!(
            store
                .save(
                    "file:中文.lnk:1#a",
                    48,
                    &StoredIcon {
                        bgra: vec![],
                        ..white.clone()
                    }
                )
                .is_err()
        );
        assert_eq!(
            store.load("file:中文.lnk:1#a", 48).unwrap().unwrap().bgra,
            white.bgra
        );
        assert!(store.load("file:中文.lnk:1#a", 96).unwrap().is_none());
        let fresh = StoredIcon {
            bgra: vec![0, 0, 255, 255, 0, 0, 255, 255],
            ..white
        };
        store.save("file:中文.lnk:1#a", 48, &fresh).unwrap();
        assert_eq!(
            store.load("file:中文.lnk:1#a", 48).unwrap().unwrap().bgra,
            fresh.bgra
        );
        std::fs::write(store.path("file:中文.lnk:1#a", 48), b"broken").unwrap();
        assert!(store.load("file:中文.lnk:1#a", 48).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
