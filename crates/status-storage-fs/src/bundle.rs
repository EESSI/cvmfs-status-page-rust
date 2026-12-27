//! Private generation format. A single line of JSON describes consecutive
//! binary bodies. The committed pointer checks the complete file against
//! accidental corruption. Public JSON and generic checkpoints stay unchanged.
use anyhow::{ensure, Context, Result};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use status_storage::{Artifact, PublicBundle, PublicPath};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub(super) enum Format {
    #[default]
    #[serde(rename = "json-v1")]
    Legacy,
    #[serde(rename = "indexed-v2")]
    Indexed,
}

impl Format {
    pub(super) fn filename(self) -> &'static str {
        match self {
            Self::Legacy => "bundle.json",
            Self::Indexed => "bundle.bin",
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Index {
    compatibility: String,
    generated_at: i64,
    artifacts: BTreeMap<String, Entry>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    content_type: String,
    length: usize,
}

pub(super) fn encode(bundle: &PublicBundle) -> Result<Vec<u8>> {
    let index = Index {
        compatibility: bundle.compatibility().to_owned(),
        generated_at: bundle.generated_at(),
        artifacts: bundle
            .artifacts()
            .iter()
            .map(|(name, artifact)| {
                (
                    name.as_str().to_owned(),
                    Entry {
                        content_type: artifact.content_type().to_owned(),
                        length: artifact.body().len(),
                    },
                )
            })
            .collect(),
    };
    let mut bytes = serde_json::to_vec(&index)?;
    bytes.reserve(
        1 + index
            .artifacts
            .values()
            .map(|entry| entry.length)
            .sum::<usize>(),
    );
    bytes.push(b'\n');
    for artifact in bundle.artifacts().values() {
        bytes.extend_from_slice(artifact.body());
    }
    Ok(bytes)
}

pub(super) fn decode(format: Format, mut bytes: Bytes) -> Result<PublicBundle> {
    if matches!(format, Format::Legacy) {
        return Ok(PublicBundle::decode(&bytes)?);
    }
    let header = bytes
        .iter()
        .position(|&b| b == b'\n')
        .context("missing bundle index")?;
    let index: Index = serde_json::from_slice(&bytes.split_to(header + 1))?;
    let mut artifacts = BTreeMap::new();
    for (path, entry) in index.artifacts {
        ensure!(entry.length <= bytes.len(), "truncated artifact");
        artifacts.insert(
            PublicPath::new(path)?,
            Artifact::from_bytes(entry.content_type, bytes.split_to(entry.length))?,
        );
    }
    ensure!(bytes.is_empty(), "trailing bundle data");
    Ok(PublicBundle::new(
        index.compatibility,
        index.generated_at,
        artifacts,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arbitrary_bytes_and_empty_artifacts_round_trip_with_strict_framing() -> Result<()> {
        let bundle = PublicBundle::new(
            "renderer".into(),
            1,
            BTreeMap::from([
                (
                    PublicPath::new("empty")?,
                    Artifact::new("text/plain", vec![])?,
                ),
                (
                    PublicPath::new("nested/data")?,
                    Artifact::new("application/octet-stream", vec![0, 255, 10, 42])?,
                ),
            ]),
        )?;
        let mut bytes = encode(&bundle)?;
        let decoded = decode(Format::Indexed, bytes.clone().into())?;
        assert_eq!(serde_json::to_vec(&decoded)?, serde_json::to_vec(&bundle)?);
        bytes.push(1);
        assert!(decode(Format::Indexed, bytes.clone().into()).is_err());
        bytes.truncate(bytes.len() - 2);
        assert!(decode(Format::Indexed, bytes.into()).is_err());
        Ok(())
    }
}
