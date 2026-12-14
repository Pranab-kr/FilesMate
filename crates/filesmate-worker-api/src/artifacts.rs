//! The binary is the trust anchor. Neither IPC nor downloaded metadata can add a URL or filename.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read},
    path::Path,
    sync::LazyLock,
};

pub const OCR: &str = "rapidocr";
pub const BGE: &str = "bge-small-en-v1.5";
pub static CATALOG: LazyLock<Vec<Pack>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("catalog.json")).expect("compiled model catalog")
});

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Pack {
    pub pack_id: String,
    pub version: String,
    pub license: String,
    pub files: Vec<Artifact>,
    pub encoder: Option<Encoder>,
}
#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Encoder {
    pub pooling: String,
    pub query_prefix: String,
    pub passage_prefix: String,
}
#[derive(Serialize, Deserialize, Debug)]
pub struct Artifact {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
    pub url: String,
}

impl Pack {
    pub fn artifact(&self, name: &str) -> io::Result<&Artifact> {
        self.files
            .iter()
            .find(|f| f.name == name)
            .ok_or_else(|| io::Error::other("unknown model artifact"))
    }
}
impl Artifact {
    /// Verify large model files without allocating the entire pack in memory.
    pub fn verify(&self, path: &Path) -> io::Result<()> {
        let file = super::input::open(path)?;
        let mut hasher = Sha256::new();
        let size = io::copy(&mut file.take(self.bytes + 1), &mut hasher)?;
        if size != self.bytes || format!("{:x}", hasher.finalize()) != self.sha256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("size or SHA-256 mismatch for {}", self.name),
            ));
        }
        Ok(())
    }

    pub fn read_verified(&self, path: &Path) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        super::input::open(path)?
            .take(self.bytes + 1)
            .read_to_end(&mut data)?;
        if data.len() as u64 != self.bytes || format!("{:x}", Sha256::digest(&data)) != self.sha256
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("size or SHA-256 mismatch for {}", self.name),
            ));
        }
        Ok(data)
    }
}
