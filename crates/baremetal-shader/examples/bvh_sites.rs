//! Counts how many of a corpus's BVH instructions sit in loops a hardware `RayQuery` could take over
//! (8 Dec, the test before porting hardware ray tracing):
//!
//!     cargo run --release -p baremetal-shader --example bvh_sites -- <folder of shader containers>
//!
//! A site is an `image_bvh*_intersect_ray` inside a natural loop with one header and one exit whose
//! body stores nothing to memory and has no barrier: the shape of an inlined traversal loop. The
//! detector is macbox-gdk's `emit/rayquery_match.rs` (GPL-3, same translator ancestry), adapted to
//! our IR. It only reads programs: nothing here changes a translation. The corpus is game data: it
//! stays on this machine, and only counts and hashes are printed.
use baremetal_shader::gfx10::{Fields, Operand};
use baremetal_shader::ir::{self, Exit, Program, Reg};
use baremetal_shader::{Container, FourCC};
use std::collections::BTreeMap;

/// The BVH instructions of `program` (`total`) and those inside a matched traversal loop.
fn census(program: &Program) -> (usize, usize) {
    let nb = program.blocks.len();
    let mut succs: Vec<Vec<usize>> = vec![Vec::new(); nb];
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); nb];
    for (b, block) in program.blocks.iter().enumerate() {
        let mut edge = |t: usize| {
            if t < nb && !succs[b].contains(&t) {
                succs[b].push(t);
                preds[t].push(b);
            }
        };
        match block.exit {
            Exit::Jump(t) => edge(t),
            Exit::Branch { taken, not_taken } => {
                edge(taken);
                edge(not_taken);
            }
            _ => {}
        }
    }
    let (mut total, mut matched) = (0, 0);
    for (b, block) in program.blocks.iter().enumerate() {
        for inst in &block.insts {
            let name = inst.name();
            if name != "image_bvh64_intersect_ray" && name != "image_bvh_intersect_ray" {
                continue;
            }
            total += 1;
            let wide = name == "image_bvh64_intersect_ray";
            let Fields::Image { addr, .. } = &inst.fields else { continue };
            let mut regs = Vec::new();
            for a in addr {
                if let Operand::Vector { reg, dwords } = *a {
                    regs.extend((0..dwords).map(|k| reg + k));
                }
            }
            let first = 1 + usize::from(wide);
            if regs.len() < first + 7 || (0..7).any(|k| inst.read(Reg::V(regs[first + k])).is_none()) {
                continue;
            }
            // The nearest enclosing natural loop with a single exit.
            let mut found = None;
            for h in (0..=b).rev() {
                let back: Vec<usize> = preds[h].iter().copied().filter(|&u| u >= h).collect();
                if back.is_empty() {
                    continue;
                }
                let mut in_loop = vec![false; nb];
                in_loop[h] = true;
                let mut stack = back;
                while let Some(u) = stack.pop() {
                    if !in_loop[u] {
                        in_loop[u] = true;
                        stack.extend(preds[u].iter().copied().filter(|&p| !in_loop[p]));
                    }
                }
                if !in_loop[b] {
                    continue;
                }
                let exits: Vec<usize> = (0..nb)
                    .filter(|&u| in_loop[u])
                    .flat_map(|u| succs[u].iter().copied())
                    .filter(|&s| !in_loop[s])
                    .collect();
                if !exits.is_empty() && exits.iter().all(|&s| s == exits[0]) {
                    found = Some(in_loop);
                    break;
                }
            }
            let Some(in_loop) = found else { continue };
            let pure = (0..nb).filter(|&u| in_loop[u]).all(|u| {
                program.blocks[u].insts.iter().all(|i| {
                    let n = i.name();
                    !n.starts_with("buffer_store")
                        && !n.starts_with("global_store")
                        && !n.starts_with("image_store")
                        && !n.starts_with("buffer_atomic")
                        && !n.starts_with("global_atomic")
                        && n != "s_barrier"
                })
            });
            if pure {
                matched += 1;
            }
        }
    }
    (total, matched)
}

fn main() {
    let dir = std::env::args().nth(1).unwrap_or_else(|| {
        eprintln!("usage: bvh_sites <folder of shader containers>");
        std::process::exit(2)
    });
    let (mut files, mut programs, mut failed) = (0usize, 0usize, 0usize);
    // Per program with BVH instructions: (instructions, matched), by a short hash of its code.
    let mut with_bvh: BTreeMap<u64, (usize, usize)> = BTreeMap::new();
    let mut paths: Vec<_> = std::fs::read_dir(&dir).expect("the corpus folder").flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let Ok(c) = Container::parse(&bytes) else { continue };
        let Some(part) = c.part(FourCC::DXIL) else { continue };
        let Ok(natives) = baremetal_shader::native_programs(part.data) else { continue };
        files += 1;
        for native in natives {
            programs += 1;
            let Ok(p) = ir::build(&native.code, native.wave64, native.vgprs) else {
                failed += 1;
                continue;
            };
            let (total, matched) = census(&p);
            if total > 0 {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                native.code.hash(&mut h);
                with_bvh.insert(h.finish(), (total, matched));
            }
        }
    }
    let full = with_bvh.values().filter(|(t, m)| t == m).count();
    let none = with_bvh.values().filter(|(_, m)| *m == 0).count();
    let insts: usize = with_bvh.values().map(|(t, _)| t).sum();
    let hit: usize = with_bvh.values().map(|(_, m)| m).sum();
    println!("{files} containers, {programs} programs ({failed} not built), {} distinct programs with BVH instructions", with_bvh.len());
    println!("  all their BVH instructions in a matched loop: {full}; none: {none}; some: {}", with_bvh.len() - full - none);
    println!("  BVH instructions: {insts}, in a matched loop: {hit} ({:.0}%)", 100.0 * hit as f64 / insts.max(1) as f64);
    for (h, (t, m)) in with_bvh.iter().filter(|(_, (t, m))| t != m).take(40) {
        println!("    not all matched: {h:016x} {m}/{t}");
    }
}
