//! The GPU detile kernel (`baremetal_metal::detile_gpu`) against the CPU's `Layout::detile`: for
//! every subresource of a spread of layouts (linear, standard and XOR modes, mip chains into the
//! tail, arrays, 3D, block-compressed elements), the kernel's linear bytes must equal the CPU's
//! byte for byte, from the same random tiled bytes. Step 1 of `BAREMETAL_GPU_TEXTURE_SYNC`.

use baremetal_formats::texture::{Desc, Dimension, Layout, Swizzle, gpu_words};

/// A small xorshift, so a failure repeats.
fn bytes(len: usize, mut seed: u64) -> Vec<u8> {
    (0..len)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect()
}

fn desc(dimension: Dimension, (width, height, depth): (u32, u32, u32), mips: u32, element_bytes: u32, block: u32, swizzle: Swizzle) -> Desc {
    Desc { dimension, width, height, depth, mips, element_bytes, block, samples: 1, swizzle }
}

#[test]
fn the_gpu_detile_kernel_gives_the_cpu_detiles_bytes() {
    let Ok(metal) = baremetal_metal::metal::Metal::new() else {
        eprintln!("no Metal device: skipped");
        return;
    };
    use Dimension::{Tex2d, Tex3d};
    let cases = [
        desc(Tex2d, (100, 60, 1), 1, 4, 1, Swizzle::LINEAR),
        desc(Tex2d, (64, 64, 1), 7, 4, 1, Swizzle::SW_256B_S),
        desc(Tex2d, (300, 200, 1), 9, 4, 1, Swizzle::SW_4KB_S),
        desc(Tex2d, (512, 256, 1), 10, 4, 1, Swizzle::SW_64KB_S),
        desc(Tex2d, (512, 512, 1), 10, 8, 1, Swizzle::SW_64KB_D),
        desc(Tex2d, (256, 256, 1), 9, 4, 1, Swizzle::SW_4KB_S_X),
        desc(Tex2d, (1024, 512, 1), 11, 4, 1, Swizzle::SW_64KB_S_X),
        desc(Tex2d, (640, 360, 1), 10, 2, 1, Swizzle::SW_64KB_R_X),
        desc(Tex2d, (512, 512, 1), 10, 1, 1, Swizzle::SW_64KB_Z_X),
        desc(Tex2d, (256, 256, 4), 9, 4, 1, Swizzle::SW_64KB_S_X),
        // Block-compressed: 8-byte (BC1) and 16-byte (BC7) blocks of 4x4 texels.
        desc(Tex2d, (1024, 1024, 1), 11, 8, 4, Swizzle::SW_64KB_S_X),
        desc(Tex2d, (512, 256, 2), 10, 16, 4, Swizzle::SW_64KB_S_X),
        desc(Tex3d, (64, 64, 16), 1, 4, 1, Swizzle::SW_64KB_S),
        desc(Tex3d, (32, 32, 32), 1, 4, 1, Swizzle::SW_64KB_D_X),
    ];
    let (mut checked, mut skipped) = (0usize, 0usize);
    for (n, d) in cases.iter().enumerate() {
        let Ok(layout) = Layout::new(d) else {
            skipped += 1;
            continue;
        };
        let tiled = bytes(layout.size as usize, 0x9E37_79B9_7F4A_7C15 ^ n as u64);
        let slices = if d.dimension == Tex3d { 1 } else { layout.slices };
        for mip in 0..layout.mips.len() as u32 {
            for slice in 0..slices {
                let Some(mut a) = layout.gpu_addressing(mip, slice) else {
                    skipped += 1;
                    continue;
                };
                let m = &layout.mips[mip as usize];
                let eb = d.element_bytes as usize;
                let (row_pitch, depth) = (m.width as usize * eb, a.words[gpu_words::DEPTH] as usize);
                let depth_pitch = row_pitch * m.height as usize;
                let mut cpu = vec![0u8; depth_pitch * depth];
                if layout.detile(&tiled, mip, slice, &mut cpu, row_pitch, depth_pitch).is_err() {
                    skipped += 1;
                    continue;
                }
                a.words[gpu_words::ROW_PITCH] = row_pitch as u32;
                a.words[gpu_words::DEPTH_PITCH] = depth_pitch as u32;
                let gpu = metal.detile_on_gpu(&tiled, &a.words, &a.tables, cpu.len()).expect("GPU detile");
                if let Some(at) = cpu.iter().zip(&gpu).position(|(c, g)| c != g) {
                    panic!("case {n} ({:?} {}x{}x{} {} B, {:?}) mip {mip} slice {slice}: first difference at byte {at} of {}", d.dimension, d.width, d.height, d.depth, d.element_bytes, d.swizzle, cpu.len());
                }
                checked += 1;
            }
        }
    }
    eprintln!("GPU detile: {checked} subresources byte-identical, {skipped} skipped");
    assert!(checked >= 60, "too few subresources checked: {checked} ({skipped} skipped)");
}
