//! `BAREMETAL_NATIVE_DEPENDENCY_SYNC` on a Metal device: untracked work stays in order where it
//! conflicts. The conflict rules themselves are CPU tests in `crate::dependencies`.

use super::*;
use crate::backend::Dispatch;
use crate::metal::Pipeline;
use objc2_foundation::NSString;

fn backend() -> (Metal, Queue) {
    let mut metal = Metal::new().unwrap().with_passes_per_buffer(0);
    metal.dependency_sync = true;
    let queue = metal.create_queue().unwrap();
    // Exercise explicit synchronization even on Macs without residency sets.
    queue.1.set(true);
    (metal, queue)
}

fn untracked_buffer(metal: &Metal) -> Buffer {
    let buf = metal
        .dev
        .newBufferWithLength_options(
            1024,
            MTLResourceOptions::StorageModeShared | MTLResourceOptions::HazardTrackingModeUntracked,
        )
        .unwrap();
    Buffer {
        base: buf.contents().as_ptr().cast(),
        buf,
        pool: false,
        title: false,
        gpu: Default::default(),
        resident: Default::default(),
        views: Default::default(),
    }
}

#[test]
fn untracked_copy_chain_orders_encoders_and_command_buffers() {
    let _flight = FLIGHTS_IN_TESTS.read().unwrap_or_else(|e| e.into_inner());
    let (metal, queue) = backend();
    let (src, a, b, out) = (
        untracked_buffer(&metal),
        untracked_buffer(&metal),
        untracked_buffer(&metal),
        untracked_buffer(&metal),
    );
    // SAFETY: the four buffers own 1024 mapped bytes and have not been submitted.
    unsafe {
        src.base.cast_mut().write_bytes(0x7e, 1024);
        for buffer in [&a, &b, &out] {
            buffer.base.cast_mut().write_bytes(0, 1024);
        }
    }
    fn copy<'a>(from: &'a Buffer, to: &'a Buffer) -> Pass<'a, Metal> {
        let op = BlitOp::Copy {
            src: (from, from.base),
            dst: (to, to.base),
            len: 1024,
        };
        Pass::Blit(vec![op])
    }
    let fence = metal.create_fence(0).unwrap();
    let passes = [copy(&src, &a), copy(&a, &b)];
    metal
        .submit_passes(
            &queue,
            &PassSubmission {
                waits: &[],
                passes: &passes,
                signals: &[],
            },
        )
        .unwrap();
    let passes = [copy(&b, &out)];
    metal
        .submit_passes(
            &queue,
            &PassSubmission {
                waits: &[],
                passes: &passes,
                signals: &[],
            },
        )
        .unwrap();
    metal
        .submit_passes(
            &queue,
            &PassSubmission {
                waits: &[],
                passes: &[],
                signals: &[(&fence, 1)],
            },
        )
        .unwrap();
    assert!(metal.wait(&fence, 1, 5000));
    // SAFETY: the title signal follows all three copies and the whole buffer is mapped.
    let bytes = unsafe { std::slice::from_raw_parts(out.base, 1024) };
    assert!(bytes.iter().all(|&value| value == 0x7e));
}

#[test]
fn clear_through_a_view_is_visible_through_its_parent_texture() {
    let _flight = FLIGHTS_IN_TESTS.read().unwrap_or_else(|e| e.into_inner());
    let (metal, queue) = backend();
    let mut desc = TextureDesc::d2(Format::Rgba8Unorm, 8, 8);
    desc.render_target = true;
    desc.mips = 2;
    let source = metal.create_texture(&desc).unwrap();
    let view = metal
        .create_texture_view(
            &source,
            &ViewDesc {
                format: Format::Rgba8Unorm,
                dim: None,
                mips: (1, 1),
                slices: (0, 1),
                swizzle: ViewDesc::IDENTITY,
            },
        )
        .unwrap();
    let target = metal
        .create_texture(&TextureDesc::d2(Format::Rgba8Unorm, 4, 4))
        .unwrap();
    let passes = [
        Pass::Render(RenderPass {
            color: vec![ColorTarget {
                texture: &view,
                clear: Some([1.0, 0.0, 0.0, 1.0]),
            }],
            depth: None,
            draws: vec![],
            barrier_before: true,
        }),
        Pass::Blit(vec![BlitOp::CopyTexture {
            src: &source,
            src_mip: 1,
            src_slice: 0,
            src_origin: [0; 3],
            dst: &target,
            dst_mip: 0,
            dst_slice: 0,
            dst_origin: [0; 3],
            size: [4, 4, 1],
        }]),
    ];
    assert!(pass_access(&passes[0]).conflicts(&pass_access(&passes[1])));
    let fence = metal.create_fence(0).unwrap();
    metal
        .submit_passes(
            &queue,
            &PassSubmission {
                waits: &[],
                passes: &passes,
                signals: &[(&fence, 1)],
            },
        )
        .unwrap();
    assert!(metal.wait(&fence, 1, 5000));
    let mut bytes = [0; 4 * 4 * 4];
    metal.read_texture(&target, 0, 0, &mut bytes, 4 * 4, 0);
    assert!(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .all(|&pixel| pixel == [255, 0, 0, 255])
    );
}

#[test]
fn disjoint_copy_cannot_pass_a_title_queue_wait() {
    let _flight = FLIGHTS_IN_TESTS.read().unwrap_or_else(|e| e.into_inner());
    let (metal, queue) = backend();
    let gate = metal.create_fence(0).unwrap();
    let done = metal.create_fence(0).unwrap();
    let src = untracked_buffer(&metal);
    let dst = untracked_buffer(&metal);
    // SAFETY: both buffers are mapped and the GPU has not used them.
    unsafe {
        src.base.cast_mut().write_bytes(0xab, 1024);
        dst.base.cast_mut().write_bytes(0, 1024);
    }
    metal
        .submit_passes(
            &queue,
            &PassSubmission {
                waits: &[(&gate, 1)],
                passes: &[],
                signals: &[],
            },
        )
        .unwrap();
    let passes = [Pass::Blit(vec![BlitOp::Copy {
        src: (&src, src.base),
        dst: (&dst, dst.base),
        len: 1024,
    }])];
    metal
        .submit_passes(
            &queue,
            &PassSubmission {
                waits: &[],
                passes: &passes,
                signals: &[],
            },
        )
        .unwrap();
    let event = queue.4.borrow().last().unwrap().event.clone();
    metal
        .submit_passes(
            &queue,
            &PassSubmission {
                waits: &[],
                passes: &[],
                signals: &[(&done, 1)],
            },
        )
        .unwrap();
    let reached_early = metal.wait(&done, 1, 20);
    let copied_early = event.signaledValue() != 0;
    // Release the GPU before asserting so a failing test leaves no blocked command buffers.
    metal.signal(&gate, 1);
    assert!(metal.wait(&done, 1, 5000));
    assert!(!reached_early && !copied_early);
    // SAFETY: the final signal covers all preceding work and the buffer stays mapped.
    assert_eq!(unsafe { *dst.base }, 0xab);
}

/// `BAREMETAL_NATIVE_COLD_SPLIT`: a submission that runs a pipeline for the first time goes in
/// pieces and keeps dependency sync. A copy chain that crosses the piece boundary still sees each
/// copy in order, and the same submission again (its pipeline has run) stays in one command buffer.
#[test]
fn a_cold_submission_splits_and_keeps_its_copy_chain_in_order() {
    let _flight = FLIGHTS_IN_TESTS.read().unwrap_or_else(|e| e.into_inner());
    let (metal, queue) = backend();
    let metal = metal.with_cold_split(2);
    let lib = metal
        .dev
        .newLibraryWithSource_options_error(
            &NSString::from_str("kernel void noop(uint i [[thread_position_in_grid]]) {}"),
            None,
        )
        .unwrap();
    let f = lib
        .newFunctionWithName(&NSString::from_str("noop"))
        .unwrap();
    let pipeline = Pipeline(
        metal
            .dev
            .newComputePipelineStateWithFunction_error(&f)
            .unwrap(),
        None,
    );
    let noop = [Dispatch {
        pipeline: &pipeline,
        root: RootArgs::default(),
        resources: vec![],
        heaps: Heaps::default(),
        heap_access: HeapAccess::default(),
        groups: [1, 1, 1],
        threads_per_group: [1, 1, 1],
        indirect: None,
        count: None,
        barrier_before: false,
    }];
    let (src, a, b, out) = (
        untracked_buffer(&metal),
        untracked_buffer(&metal),
        untracked_buffer(&metal),
        untracked_buffer(&metal),
    );
    fn copy<'a>(from: &'a Buffer, to: &'a Buffer) -> Pass<'a, Metal> {
        Pass::Blit(vec![BlitOp::Copy {
            src: (from, from.base),
            dst: (to, to.base),
            len: 1024,
        }])
    }
    let fence = metal.create_fence(0).unwrap();
    for (round, value) in [(1u64, 0x5au8), (2, 0xa5)] {
        // SAFETY: the four buffers own 1024 mapped bytes and the GPU is idle.
        unsafe {
            src.base.cast_mut().write_bytes(value, 1024);
            for buffer in [&a, &b, &out] {
                buffer.base.cast_mut().write_bytes(0, 1024);
            }
        }
        let passes = [
            Pass::Compute(&noop),
            copy(&src, &a),
            copy(&a, &b),
            copy(&b, &out),
        ];
        let before = metal.command_buffers();
        metal
            .submit_passes(
                &queue,
                &PassSubmission {
                    waits: &[],
                    passes: &passes,
                    signals: &[(&fence, round)],
                },
            )
            .unwrap();
        assert!(
            metal.wait(&fence, round, 5000),
            "round {round}: the last piece signals"
        );
        let expected = if round == 1 { 2 } else { 1 };
        assert_eq!(
            metal.command_buffers() - before,
            expected,
            "round {round}: command buffers"
        );
        // SAFETY: the GPU is done with the buffer.
        let bytes = unsafe { std::slice::from_raw_parts(out.base, 1024) };
        assert!(
            bytes.iter().all(|&x| x == value),
            "round {round}: the chain ran out of order"
        );
    }
}
