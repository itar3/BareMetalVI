//! The structure builder's coherent memory (`lower::builder`,
//! `Options::builder_coherent`): a coherent load and an atomic through a
//! computed title address get the globally coherent view and their fences
//! with the option, and neither without it.

use super::lower;
use crate::native::{ComputeIo, HwStage, NativeProgram, RootParam, RootType, StageIo};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;
const S_WAITCNT_ALL: u32 = 0xBF8C_0000;
/// VOP1 `v_mov_b32 v1, 0`.
const V_MOV_V1_ZERO: u32 = 0x7E00_0000 | 1 << 17 | 0x01 << 9 | 128;

/// GLOBAL `op` with address `s[0:1] + v1 + offset`, data `v2`, `glc` as given.
const fn global(op: u32, glc: bool, offset: u32) -> [u32; 2] {
    [0x37 << 26 | op << 18 | 2 << 14 | (glc as u32) << 16 | offset, 1 | 2 << 8 | 2 << 24]
}

/// A load with `glc` (a builder's poll), an atomic and a store, all at the title address the
/// root constants s[0:1] hold, lowered for the native host.
fn lowered(builder_coherent: bool) -> lower::Lowered {
    let mut w = vec![V_MOV_V1_ZERO];
    w.extend(global(12, true, 0)); // global_load_dword v2, v1, s[0:1] glc
    w.push(S_WAITCNT_ALL);
    w.extend(global(50, false, 4)); // global_atomic_add v1, v2, s[0:1] offset:4
    w.extend(global(28, false, 8)); // global_store_dword v1, v2, s[0:1] offset:8
    w.push(S_ENDPGM);
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 4,
        layout: vec![RootParam {
            root: RootType::Constants,
            table_offset_dwords: 0,
            sgprs: 2,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }],
        used: Vec::new(),
        io: StageIo::Cs(ComputeIo { rsrc2: 2 << 1, threads: [1, 1, 1] }),
        code: w.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
    let io = io::raise(&p, &native).expect("io::raise");
    lower::lower(&lower::Parts {
        descriptor_as_data: false, cbv_from_memory: false,
        volume_uav_range: false,
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
        mesh_fit: Default::default(),
        atomic_locks: false,
        bias_as_gradients: false,
        narrow_waves: false,
        wave32_host: false,
        zero_copy_memory: true,
        rect_list: false,
        copy_params: [0; 32],
        bvh_no_hit: false,
        builder_coherent,
        view_marks: false,
        read_marks: false,
    })
    .expect("lower")
}

#[test]
fn a_builder_programs_coherent_load_and_atomic_are_fenced_through_coherent_views() {
    let plain = lowered(false);
    assert!(plain.memory, "the accesses are title memory");
    assert_eq!(plain.barriers, 0, "no fences without the option");
    assert_eq!(plain.coherent_handles, 0, "no coherent views without the option");

    let coherent = lowered(true);
    // One fence before the glc load, one each side of the atomic.
    assert_eq!(coherent.barriers, 3);
    // The load, the atomic and the store each take the coherent UAV.
    assert_eq!(coherent.coherent_handles, 3);
}

/// A program of `body`'s GLOBAL instructions (each followed by a wait), as `ir::build` gives it.
fn program(body: &[[u32; 2]]) -> ir::Program {
    let mut w = vec![V_MOV_V1_ZERO];
    for inst in body {
        w.extend(inst);
        w.push(S_WAITCNT_ALL);
    }
    w.push(S_ENDPGM);
    let code: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
    ir::build(&code, false, 4).expect("ir::build")
}

/// Coherent views are for the builder programs that read what another group of their dispatch
/// wrote: those with a coherent load or an atomic. The others keep plain, cached views.
#[test]
fn only_builder_programs_that_read_across_groups_need_coherent_views() {
    assert!(lower::needs_coherence(&program(&[global(12, true, 0)])), "a glc load");
    assert!(lower::needs_coherence(&program(&[global(50, false, 4)])), "an atomic");
    assert!(lower::needs_coherence(&program(&[global(12, false, 0), global(50, false, 4)])), "a plain load and an atomic");
    assert!(!lower::needs_coherence(&program(&[global(12, false, 0), global(28, false, 8)])), "a plain load and a store");
    assert!(!lower::needs_coherence(&program(&[])), "no memory access");
}
