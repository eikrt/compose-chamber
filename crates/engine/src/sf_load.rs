//! SoundFont loading, with a fallback that strips non-standard INFO sub-chunks
//! (e.g. the nested `LIST xdta` written by SpessaFont) that rustysynth rejects.

use anyhow::{Context, Result, bail};
use rustysynth::SoundFont;
use std::path::Path;
use std::sync::Arc;

pub fn load(path: &Path) -> Result<Arc<SoundFont>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    match SoundFont::new(&mut &bytes[..]) {
        Ok(sf) => Ok(Arc::new(sf)),
        Err(first) => {
            let fixed = sanitize(&bytes).with_context(|| format!("sanitizing {}", path.display()))?;
            SoundFont::new(&mut &fixed[..])
                .map(Arc::new)
                .map_err(|e| anyhow::anyhow!("{}: {first:?} / after sanitize: {e:?}", path.display()))
        }
    }
}

const INFO_IDS: &[&[u8; 4]] = &[
    b"ifil", b"isng", b"INAM", b"irom", b"iver", b"ICRD", b"IENG", b"IPRD", b"ICOP", b"ICMT",
    b"ISFT",
];

fn u32le(b: &[u8], at: usize) -> Result<usize> {
    let s = b.get(at..at + 4).context("truncated chunk header")?;
    Ok(u32::from_le_bytes(s.try_into().unwrap()) as usize)
}

/// Rebuild the RIFF file keeping only the standard sub-chunks of the INFO list.
fn sanitize(b: &[u8]) -> Result<Vec<u8>> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"sfbk" {
        bail!("not a RIFF sfbk file");
    }
    let end = (8 + u32le(b, 4)?).min(b.len());
    let mut body = Vec::with_capacity(b.len());
    body.extend_from_slice(b"sfbk");
    let mut p = 12;
    while p + 8 <= end {
        let id = &b[p..p + 4];
        let size = u32le(b, p + 4)?;
        let data = b.get(p + 8..p + 8 + size).context("truncated chunk")?;
        if id == b"LIST" && data.get(0..4) == Some(b"INFO") {
            let mut info = b"INFO".to_vec();
            let mut q = 4;
            while q + 8 <= data.len() {
                let sid = &data[q..q + 4];
                let ssize = u32le(data, q + 4)?;
                let padded = ssize + (ssize & 1);
                let chunk = data.get(q..q + 8 + padded).unwrap_or(&data[q..]);
                if INFO_IDS.iter().any(|k| &k[..] == sid) {
                    info.extend_from_slice(chunk);
                }
                q += 8 + padded;
            }
            body.extend_from_slice(b"LIST");
            body.extend_from_slice(&(info.len() as u32).to_le_bytes());
            body.extend_from_slice(&info);
        } else {
            body.extend_from_slice(&b[p..p + 8 + size]);
            if size & 1 == 1 {
                body.push(0);
            }
        }
        p += 8 + size + (size & 1);
    }
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}
