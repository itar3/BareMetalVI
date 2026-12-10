//! Descriptors read as data (`Options::descriptor_as_data`; module notes): a scalar load through
//! a root descriptor's address reads the resource's own memory. Without the setting the load is
//! taken for a descriptor load and refused.
//!
//! Hand-built GFX10 programs, ported from bulbulogludemir's VIctory-Metal fork
//! (`emit/descriptor_as_data_tests.rs`, first written in the ScarlettMac fork).

use super::lower::{self, Parts};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;
const S_WAITCNT_LGKM: u32 = 0xBF8C_C07F; // s_waitcnt lgkmcnt(0)
const NULL_SGPR: u32 = 125;

/// `s_mov_b32 s<sdst>, s<src0>` (128 + k: the constant k).
const fn s_mov(sdst: u32, src0: u32) -> u32 {
    0xBE80_0000 | sdst << 16 | 0x03 << 8 | src0
}

/// `s_load_dwordx<2 or 4> s[sdst:], s[sbase:+2], offset` (`op` 1: x2, 2: x4).
const fn s_load(op: u32, sdst: u32, sbase: u32, offset: u32) -> [u32; 2] {
    [0xF400_0000 | op << 18 | sdst << 6 | (sbase >> 1), NULL_SGPR << 25 | offset]
}

/// `v_mov_b32 v<dst>, s<src>`.
const fn v_mov(dst: u32, src: u32) -> u32 {
    0x7E00_0200 | dst << 17 | src
}

/// `buffer_store_dword v<vdata>, v16, s[sbase:+4], 0 offen`.
const fn store(vdata: u32, sbase: u32) -> [u32; 2] {
    [0xE070_1000, 0x8000_0010 | (sbase >> 2) << 16 | vdata << 8]
}

/// A root descriptor's address in `s[0:1]` and a table in `s2` with a raw UAV at dword 0: the
/// 32 threads read eight bytes of the resource at +4 and each stores the first dword to its own
/// four bytes of the UAV.
fn root_descriptor_dwords() -> NativeProgram {
    let mut w = vec![s_mov(3, 0x80)]; // s_mov_b32 s3, 0
    w.extend(s_load(1, 8, 0, 4)); // s_load_dwordx2 s[8:9], s[0:1], 4
    w.extend(s_load(2, 12, 2, 0)); // s_load_dwordx4 s[12:15], s[2:3], 0
    w.extend([S_WAITCNT_LGKM, 0x3420_0085 /* v_lshlrev_b32 v16, 5, v0 */, v_mov(1, 8)]);
    w.extend(store(1, 12));
    w.push(S_ENDPGM);
    let param = |root, sgprs, user_data, slot| RootParam {
        root,
        table_offset_dwords: 0,
        sgprs,
        base_register: 0,
        user_data,
        slot,
    };
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 32,
        layout: vec![param(RootType::Descriptor, 2, 0, 0), param(RootType::Table, 1, 2, 1)],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 2,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo { rsrc2: 1 << 1, threads: [32, 1, 1] }),
        code: w.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// The lowering as the native host makes it, or why it was stopped.
fn lowered(native: &NativeProgram, descriptor_as_data: bool) -> Result<lower::Lowered, String> {
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
    let io = io::raise(&p, native).expect("io::raise");
    lower::lower(&Parts {
        builder_coherent: false,
        volume_uav_range: false,
        native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
        mesh_fit: Default::default(),
        view_marks: false,
        read_marks: false,
        atomic_locks: false,
        bias_as_gradients: false,
        narrow_waves: false,
        wave32_host: true,
        zero_copy_memory: true,
        rect_list: false,
        copy_params: [0; 32],
        bvh_no_hit: false,
        descriptor_as_data,
        cbv_from_memory: false,
    })
    .map_err(|e| e.to_string())
}

/// Refused by default as "a descriptor read only as data"; with the setting a title memory read
/// (the page table).
#[test]
fn a_root_descriptors_dwords_are_its_memory() {
    let program = root_descriptor_dwords();
    let Err(refused) = lowered(&program, false) else { panic!("translated without the setting") };
    assert!(refused.contains("a descriptor read only as data"), "{refused}");
    let made = lowered(&program, true).expect("translated with the setting");
    assert!(made.memory, "the resource's memory is read");
}
