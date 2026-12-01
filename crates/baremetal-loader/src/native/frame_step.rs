//! The known build's two RIP-relative simulation time-step loads (#627).

use super::NativeImage;
use anyhow::{Result, ensure};

const STOCK_STEP: f32 = 1.0 / 15.0;
const STOCK: usize = 0x0615_9ec0;
const LOADS: [(usize, u8); 2] = [(0x0222_6045, 3), (0x0222_6833, 0)];
const LONGER: [(usize, f32); 4] = [
    (0x05fc_7020, 0.10),
    (0x0615_a6b8, 0.125),
    (0x0615_9f8c, 0.20),
    (0x0615_9ca4, 0.25),
];
const LOAD_LEN: usize = 8;

fn requested(value: &str) -> Option<(usize, f32)> {
    let seconds: f32 = value.trim().parse().ok()?;
    if !(seconds > STOCK_STEP && seconds <= 0.25) {
        return None;
    }
    LONGER
        .into_iter()
        .min_by(|a, b| (a.1 - seconds).abs().total_cmp(&(b.1 - seconds).abs()))
}

fn displacement(load: usize, register: u8, code: [u8; LOAD_LEN], target: usize) -> Result<i32> {
    // VEX.128.F3.0F.WIG, MOVSS, ModRM for [RIP+disp32].
    let form = [0xc5, 0xfa, 0x10, (register << 3) | 5];
    ensure!(code[..4] == form, "unexpected timer load at +{load:#x}");
    let relative = i32::from_le_bytes(code[4..].try_into().expect("disp32"));
    let end = load + LOAD_LEN;
    ensure!(
        end.checked_add_signed(relative as isize) == Some(STOCK),
        "unexpected timer constant at +{load:#x}"
    );
    Ok(i32::try_from(i64::try_from(target)? - i64::try_from(end)?)?)
}

impl NativeImage {
    /// Retargets both timer loads in a known executable before it is protected or run.
    pub fn patch_frame_step(&self, option: &str) -> Result<Option<f32>> {
        let Some((target, seconds)) = requested(option) else {
            return Ok(None);
        };
        ensure!(
            !self.patched.load(std::sync::atomic::Ordering::Acquire),
            "image already finalized"
        );
        ensure!(
            self.checked_read::<u32>(STOCK)? == STOCK_STEP.to_bits(),
            "wrong stock timer constant"
        );
        ensure!(
            self.checked_read::<u32>(target)? == seconds.to_bits(),
            "wrong selected timer constant"
        );
        let mut offsets = [0; LOADS.len()];
        for (offset, (at, register)) in offsets.iter_mut().zip(LOADS) {
            *offset = displacement(at, register, self.checked_read(at)?, target)?;
        }
        // The full instructions were in range, and both were verified before either is changed.
        for ((at, _), offset) in LOADS.into_iter().zip(offsets) {
            self.checked_write(at + 4, offset.to_le_bytes())?;
        }
        Ok(Some(seconds))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_the_nearest_tested_step() {
        assert_eq!(requested(" 0.25 "), Some(LONGER[3]));
        assert_eq!(requested("0.12"), Some(LONGER[1]));
        for value in ["", "0", "0.05", "0.30", "inf", "nan"] {
            assert_eq!(requested(value), None, "{value}");
        }
    }

    #[test]
    fn checked_load_is_retargeted_without_changing_the_opcode() {
        for (at, register) in LOADS {
            let end = at + LOAD_LEN;
            let mut load = [0; LOAD_LEN];
            load[..4].copy_from_slice(&[0xc5, 0xfa, 0x10, (register << 3) | 5]);
            load[4..].copy_from_slice(&((STOCK - end) as i32).to_le_bytes());
            let target = LONGER[3].0;
            assert_eq!(
                displacement(at, register, load, target).unwrap(),
                (target - end) as i32
            );
            load[4] ^= 1;
            assert!(displacement(at, register, load, target).is_err());
            load[4] ^= 1;
            load[3] ^= 8;
            assert!(displacement(at, register, load, target).is_err());
        }
    }
}
