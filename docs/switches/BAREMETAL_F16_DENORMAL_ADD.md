# `BAREMETAL_F16_DENORMAL_ADD`

`BAREMETAL_F16_DENORMAL_ADD=1`: every f32-to-f16 narrowing the translator emits (`Lower::narrow16`: `v_cvt_f16_f32`, the half results of `v_fma_mix*`, the packed 16-bit arithmetic of `packed16` and a guessed pipeline's half inputs) rounds results below the smallest normal half (f32 inputs under 2^-14) to nearest even with one f32 add of 0.5, instead of the integer path on the bits (#607).

Adding 0.5 (`0x3F00_0000`) to such an input leaves the half's denormal mantissa in the sum's low ten bits, in units of 2^-24, already rounded to nearest even by the add; the sum's bits less 0.5's bits are the half. An f32 denormal input, flushed to zero or not, gives exactly 0.5 and so 0, as the bit path does. The toward-zero mode, normal halves, overflow, infinities, NaN payloads and the sign are unchanged.

Off by default. Set `1` to enable it. It is a translation switch: translations made with it are cached apart from those made without it.

## Checks

- `narrow16_tests` (`crates/baremetal-shader/src/emit/lower.rs`) compares the two paths on every f32 below the smallest normal half (both signs) and on every 4,099th f32, with and without f32 denormal flushing; `--ignored` runs all 2^32 inputs.
