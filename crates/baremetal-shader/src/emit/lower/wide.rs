//! `BAREMETAL_SHADER_OPT` bit 64 (a translation switch, off by default): the dwords of one
//! console load (`s_buffer_load_dwordx2` to `x16` from a raw view, `global_load_dwordx2` to `x4`)
//! read by one `rawBufferLoad` for every four of them instead of one each.

use super::{Lower, Tail};
use crate::emit::bitcode::{Attr, Bin, V};

/// Whether the dwords of one console load are read four a call: bit 64 of
/// `BAREMETAL_SHADER_OPT` (a number, decimal or `0x` hex; its other bits mean nothing yet).
pub(super) fn wide_loads() -> bool {
    #[cfg(test)]
    if let Some(on) = WIDE_LOADS.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shader_opt_wide(std::env::var("BAREMETAL_SHADER_OPT").ok().as_deref()))
}

#[cfg(test)]
thread_local! {
    /// [`wide_loads`] for the test running on this thread.
    pub(crate) static WIDE_LOADS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `BAREMETAL_SHADER_OPT`'s bit 64; off when unset or unreadable. Pure, for testing.
pub(super) fn shader_opt_wide(value: Option<&str>) -> bool {
    let bits = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    bits.is_some_and(|b: u32| b & 64 != 0)
}

impl Lower<'_> {
    /// `count` dwords from byte `addr` on of the raw view `h`, as integers, read in the current
    /// block by one call for every four of them, each then taken from `tail`'s page where it lies
    /// there ([`Self::tail_pick`], per dword as without the switch). They are the dwords of ONE
    /// console load: the same bytes a call a dword reads. Loads of different console
    /// instructions are never joined.
    ///
    /// A call a dword reads dword `k` at `addr + 4k`, wrapping at 32 bits; the host's bounds
    /// check of a call of four adds in 64 bits, per channel (docs/native-host-2.md,
    /// `title_load_tail`). So each group of four is one call only where its offset,
    /// `addr + 4 * first` as the per-dword reads add it, is a constant whose bytes all lie below
    /// 2^32; anywhere else (an offset computed at run time, or one that wraps) its dwords are
    /// read a call each, as without the switch. Channels past a view's end read zero, as single
    /// dwords there do.
    pub(super) fn wide_dwords(&mut self, h: V, addr: V, count: u32, tail: Option<Tail>) -> Vec<V> {
        let c = self.cur;
        let (u, al) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
        let base = self.s.m.int_value(addr).map(|x| x as u32);
        let mut out = Vec::with_capacity(count as usize);
        let read = |l: &mut Self, out: &mut Vec<V>, a: V, n: u32| {
            let mask = l.s.m.i8((1u8 << n) - 1);
            let r = l.s.op(
                c,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                l.s.t.res_ret,
                139,
                &[h, a, u, mask, al],
            );
            for k in 0..n {
                let x = l.s.m.extract(c, r, k);
                out.push(l.as_int(x));
            }
        };
        for first in (0..count).step_by(4) {
            let n = (count - first).min(4);
            let start = base.map(|b| b.wrapping_add(4 * first));
            if start.is_some_and(|s| u64::from(s) + u64::from(4 * n) <= 1 << 32) {
                let a = match first {
                    0 => addr,
                    _ => {
                        let off = self.s.m.i32(4 * first);
                        self.s.m.bin(c, Bin::Add, addr, off)
                    }
                };
                read(self, &mut out, a, n);
                continue;
            }
            for k in first..first + n {
                let off = self.s.m.i32(4 * k);
                let a = self.s.m.bin(c, Bin::Add, addr, off);
                read(self, &mut out, a, 1);
            }
        }
        (0..count)
            .map(|k| self.tail_pick(tail, k, out[k as usize]))
            .collect()
    }
}
