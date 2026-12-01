//! A fast content hash for telling whether texture memory changed (not cryptographic).
//!
//! Texture sync hashes hundreds of MiB of title memory a second. The process runs under Rosetta,
//! where BLAKE3's x86 SIMD paths are translated and slow (about 1.5 GB/s measured in a world run);
//! change detection needs no collision resistance against an adversary, only a negligible chance
//! of two different contents hashing alike. Four 64-bit multiply-rotate lanes over 32-byte blocks
//! (scalar integer work, which Rosetta translates one to one), folded into 128 bits.
//!
//! The result does not depend on how the input is split across `update` calls.

const P1: u64 = 0x9E37_79B1_85EB_CA87;
const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const P3: u64 = 0x1656_67B1_9E37_79F9;
const P4: u64 = 0x85EB_CA77_C2B2_AE63;

/// A 128-bit content hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Hash([u64; 2]);

impl Hash {
    #[cfg(test)]
    pub fn as_u64(&self) -> u64 {
        self.0[0]
    }

    /// Its first word (logs).
    pub(crate) fn first_word(&self) -> u64 {
        self.0[0]
    }

    /// A hash from its two words, as the GPU probe hash (`baremetal_metal::probe_gpu`) writes it.
    pub(crate) fn from_words(words: [u64; 2]) -> Hash {
        Hash(words)
    }
}

/// The hash of `bytes` in one call.
pub fn hash(bytes: &[u8]) -> Hash {
    let mut h = Hasher::new();
    h.update(bytes);
    h.finalize()
}

#[derive(Clone)]
pub struct Hasher {
    lanes: [u64; 4],
    pending: [u8; 32],
    pending_len: usize,
    total: u64,
}

impl Default for Hasher {
    fn default() -> Self {
        Self::new()
    }
}

#[inline(always)]
fn round(acc: u64, word: u64) -> u64 {
    acc.wrapping_add(word.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1)
}

impl Hasher {
    pub fn new() -> Self {
        Hasher {
            lanes: [P1.wrapping_add(P2), P2, 0, 0u64.wrapping_sub(P1)],
            pending: [0; 32],
            pending_len: 0,
            total: 0,
        }
    }

    #[inline(always)]
    fn block(&mut self, b: &[u8]) {
        let w = |i: usize| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
        self.lanes[0] = round(self.lanes[0], w(0));
        self.lanes[1] = round(self.lanes[1], w(1));
        self.lanes[2] = round(self.lanes[2], w(2));
        self.lanes[3] = round(self.lanes[3], w(3));
    }

    pub fn update(&mut self, mut bytes: &[u8]) -> &mut Self {
        self.total = self.total.wrapping_add(bytes.len() as u64);
        if self.pending_len > 0 {
            let take = (32 - self.pending_len).min(bytes.len());
            self.pending[self.pending_len..self.pending_len + take].copy_from_slice(&bytes[..take]);
            self.pending_len += take;
            bytes = &bytes[take..];
            if self.pending_len < 32 {
                return self;
            }
            let p = self.pending;
            self.block(&p);
            self.pending_len = 0;
        }
        let (chunks, rest) = bytes.as_chunks::<32>();
        for c in chunks {
            self.block(c);
        }
        self.pending[..rest.len()].copy_from_slice(rest);
        self.pending_len = rest.len();
        self
    }

    pub fn finalize(&self) -> Hash {
        let mut l = self.lanes;
        // The tail, zero-padded, with its length folded in below (so trailing zeros count).
        let mut tail = [0u8; 32];
        tail[..self.pending_len].copy_from_slice(&self.pending[..self.pending_len]);
        for (i, lane) in l.iter_mut().enumerate() {
            let w = u64::from_le_bytes(tail[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
            *lane = round(*lane, w ^ (self.pending_len as u64).wrapping_mul(P3));
        }
        let mix = |mut x: u64| {
            x ^= x >> 33;
            x = x.wrapping_mul(P2);
            x ^= x >> 29;
            x = x.wrapping_mul(P3);
            x ^ (x >> 32)
        };
        let a = l[0].rotate_left(1) ^ l[1].rotate_left(7) ^ l[2].rotate_left(12) ^ l[3].rotate_left(18);
        let b = l[0].wrapping_add(l[1].wrapping_mul(P4)) ^ l[2].wrapping_mul(P1) ^ l[3].rotate_left(29);
        let len = self.total.wrapping_mul(P4);
        Hash([mix(a ^ len), mix(b.wrapping_add(len) ^ P3)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hash_does_not_depend_on_how_the_input_is_split() {
        let bytes: Vec<u8> = (0..10_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let whole = hash(&bytes);
        for split in [1, 7, 31, 32, 33, 64, 999, 4096] {
            let mut h = Hasher::new();
            for c in bytes.chunks(split) {
                h.update(c);
            }
            assert_eq!(h.finalize(), whole, "split {split}");
        }
    }

    #[test]
    fn any_changed_byte_or_length_changes_the_hash() {
        let bytes = vec![0u8; 4096];
        let base = hash(&bytes);
        for at in [0, 1, 31, 32, 2047, 4095] {
            let mut b = bytes.clone();
            b[at] = 1;
            assert_ne!(hash(&b), base, "byte {at}");
        }
        assert_ne!(hash(&bytes[..4095]), base, "a shorter run of zeros");
        assert_ne!(hash(&[]), hash(&[0]));
    }

    /// `cargo test --release --target x86_64-apple-darwin -p baremetal-gpu content_hash -- --ignored
    /// --nocapture`: throughput against BLAKE3 in the process's own (translated) architecture.
    #[test]
    #[ignore]
    fn throughput_against_blake3() {
        let bytes = vec![0x5Au8; 64 << 20];
        let t = std::time::Instant::now();
        let mut x = 0;
        for _ in 0..8 {
            x ^= hash(&bytes).as_u64();
        }
        let fast = t.elapsed();
        let t = std::time::Instant::now();
        let mut y = 0u8;
        for _ in 0..8 {
            y ^= blake3::hash(&bytes).as_bytes()[0];
        }
        let slow = t.elapsed();
        let gbs = |d: std::time::Duration| 8.0 * 64.0 / 1024.0 / d.as_secs_f64();
        println!("content_hash {:.2} GB/s, blake3 {:.2} GB/s ({x:x} {y:x})", gbs(fast), gbs(slow));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod gpu_tests {
    //! The GPU probe hash (`baremetal_metal::probe_gpu`, step 2b of `BAREMETAL_GPU_TEXTURE_SYNC`)
    //! against this hash: the same ranges of the same random memory, split in many ways, with some
    //! ranges read as zeros, must hash alike bit for bit.
    use super::*;

    #[test]
    fn the_gpu_probe_hash_equals_the_content_hash() {
        let Ok(metal) = baremetal_metal::metal::Metal::new() else {
            eprintln!("no Metal device: skipped");
            return;
        };
        let mut seed = 0xD1B5_4A32_D192_ED03u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mem: Vec<u8> = (0..(1usize << 20)).map(|_| next() as u8).collect();
        let mut probes = Vec::new();
        let mut expected = Vec::new();
        for p in 0..400 {
            let ranges_n = 1 + (next() % 12) as usize;
            let mut ranges = Vec::new();
            let mut h = Hasher::new();
            for _ in 0..ranges_n {
                let len = match p % 4 {
                    0 => 256,
                    1 => (next() % 64) as usize,
                    2 => 1 + (next() % 5000) as usize,
                    _ => 32,
                };
                let off = (next() as usize) % (mem.len() - len);
                let zero = next() % 7 == 0;
                if zero {
                    h.update(&vec![0u8; len]);
                } else {
                    h.update(&mem[off..off + len]);
                }
                ranges.push((off as u64, len as u32, zero));
            }
            expected.push(h.finalize().0);
            probes.push(ranges);
        }
        probes.push(Vec::new());
        expected.push(Hasher::new().finalize().0);
        let got = metal.probe_hashes_on_gpu(&mem, &probes).expect("GPU probe hashes");
        for (i, (g, e)) in got.iter().zip(&expected).enumerate() {
            assert_eq!(g, e, "probe {i}: {:?}", probes[i]);
        }
        eprintln!("GPU probe hash: {} probes equal to the content hash", got.len());
    }
}
