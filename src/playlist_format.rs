use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use crate::models::Playlist;

const MAGIC: &[u8; 4] = b"OMPL";
const SCHEMA_VERSION: u8 = 1;

#[derive(Debug, Serialize, Deserialize)]
pub struct OmplEnvelope {
    pub schema_version: u8,
    pub exported_by: String,
    pub playlist: Playlist,
}

pub fn export_ompl<P: AsRef<Path>>(path: P, playlist: &Playlist) -> Result<()> {
    let envelope = OmplEnvelope {
        schema_version: SCHEMA_VERSION,
        exported_by: format!("omnimedia-linux/{}", env!("CARGO_PKG_VERSION")),
        playlist: playlist.clone(),
    };
    let json_bytes = serde_json::to_vec(&envelope)?;
    let compressed = zstd::encode_all(json_bytes.as_slice(), 3)
        .context("Failed to compress playlist with Zstandard")?;

    let mut file = File::create(path)?;
    file.write_all(MAGIC)?;
    file.write_all(&[SCHEMA_VERSION])?;
    file.write_all(&compressed)?;
    file.flush()?;
    Ok(())
}

pub fn import_ompl<P: AsRef<Path>>(path: P) -> Result<Playlist> {
    let mut file = File::open(path)?;
    let mut header = [0u8; 5];
    file.read_exact(&mut header).context("File too small to be a valid .ompl")?;
    if &header[0..4] != MAGIC {
        bail!("Invalid .ompl file: missing OMPL magic header");
    }
    if header[4] != SCHEMA_VERSION {
        bail!("Unsupported .ompl schema version: {}", header[4]);
    }
    let mut compressed = Vec::new();
    file.read_to_end(&mut compressed)?;
    let decompressed = zstd::decode_all(compressed.as_slice())
        .context("Failed to decompress .ompl payload")?;
    let envelope: OmplEnvelope = serde_json::from_slice(&decompressed)?;
    Ok(envelope.playlist)
}
