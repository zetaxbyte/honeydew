//! Lemon Sampler settings shared by copies of an audio clip inside one channel.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};

/// A clip's sampler identity and normalized parameter values. Copies keep the identity; loading another sample
/// starts a fresh identity even when the file is the same. An empty parameter map uses Lemon Sampler's defaults
/// (including Resample mode).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ClipSampler {
    pub group: u64,
    #[serde(default)]
    pub params: BTreeMap<String, f32>,
}

impl ClipSampler {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let guid = super::random_guid(NEXT.fetch_add(1, Ordering::Relaxed) as i32);
        Self {
            group: u64::from_le_bytes(guid[..8].try_into().unwrap()).max(1),
            params: BTreeMap::new(),
        }
    }

    /// A legacy clip needs an identity before a user copies it. Deterministic for a file's chunk, so opening the
    /// same project twice gives the same song model. Subsequent saves carry this identity in `HDSm`.
    pub(crate) fn legacy(path: &str, payload: &[u8]) -> Self {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update((path.len() as u64).to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update(payload);
        let digest = hasher.finalize();
        Self {
            group: u64::from_le_bytes(digest[..8].try_into().unwrap()).max(1),
            params: BTreeMap::new(),
        }
    }

    pub(crate) fn valid(&self) -> bool {
        self.group != 0
            && self.params.len() <= 512
            && self.params.iter().all(|(id, value)| {
                !id.is_empty()
                    && id.len() <= 128
                    && value.is_finite()
                    && (0.0..=1.0).contains(value)
            })
    }
}

impl Default for ClipSampler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_identity_is_stable_across_platforms() {
        let sampler = ClipSampler::legacy("FL01/CHNL[1]/TRKH[0]/CLIP[0]", b"legacy audio clip");
        assert_eq!(sampler.group, 0x6be3_27cc_4ea8_71c9);
        assert_ne!(
            ClipSampler::legacy("ab", b"c").group,
            ClipSampler::legacy("a", b"bc").group
        );
    }
}
