//! `LVINUX_MESH_EXACT=1`: a mesh program tells the host its own vertex and
//! primitive counts instead of the declared maxima.
//!
//! The console program sends its counts from thread 0 in one output
//! allocation request (`s_sendmsg` 9, `m0 = vertices | primitives << 12`),
//! inside a branch only thread 0 takes; DXIL wants one
//! `setMeshOutputCounts` that dominates every output write, with the same
//! values in every thread. The two count values are made in the block before
//! that branch, which every lane runs ([`plan`]): the call goes at that
//! block's exit, and the exports then write only lanes below the counts
//! (`lvinux_shader::emit::lower`'s `mesh_counts_at`).
//!
//! [`plan`] proves that shape from the IR and nowhere else. A program whose
//! shape is not proven keeps the declared maxima: the counts are the host's
//! then, and every lane still writes only its own vertex and primitive. The
//! two sides are the LARP fork's report/verify distinction (`LARP_MESH_EXACT`,
//! `target/fork-review/vodka` `crates/larp-shader/src/emit/meshexact.rs`
//! `plan`): the proof is the same; the fork's report buffer and its second,
//! compared lowering are not ported, because this route is opt-in and its
//! counts are part of the translation (the shader cache keys the switch).
//!
//! The count values are reads of scalar registers, which are one value for
//! the whole wave: the values the call is made with are the same in every
//! thread, as DXIL requires, without the fork's `waveActiveAllEqual` check.
//! Where a count value has no host form at the block's exit (a def the
//! lowering has not reached, say), the lowering falls back to the maxima
//! there: the block still dominates every export, so the call is valid.

use std::collections::{HashMap, HashSet};

use crate::gfx10::{Fields, Operand};
use crate::ir::{Exit, M0, Program, Reg, Value};

/// Whether `LVINUX_MESH_EXACT=1` (off by default; exactly `1`, as
/// `asked_for!`): a mesh program takes its own counts where [`plan`] proves
/// the shape. Part of the shader cache's key (`lvinux-gpu`'s `KEYED`).
pub(crate) fn mesh_exact() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_MESH_EXACT.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LVINUX_MESH_EXACT").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    /// A test's choice for [`mesh_exact`], for its thread only.
    pub(crate) static TEST_MESH_EXACT: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Runs `f` with [`mesh_exact`] answering `on` on this thread: a test's
/// lowering, as a run with the switch set (or without it).
#[cfg(test)]
pub(crate) fn with_mesh_exact<T>(on: bool, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_MESH_EXACT.set(self.0);
        }
    }
    let _reset = Reset(TEST_MESH_EXACT.replace(Some(on)));
    f()
}

/// Where the counts are and where the call goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Plan {
    /// IR block D: the request block's immediate dominator; the call goes at
    /// its exit.
    pub block: usize,
    pub vertices: Value,
    pub primitives: Value,
}

const SHAPE: &str = "m0 shape";

/// The count plan of mesh program `p`, whose exports lie in `export_blocks`,
/// or why there is none: exactly one allocation request
/// (`s_sendmsg` id `alloc_req`), its `m0` an `s_or_b32` of a value and a
/// value shifted by 12, both made outside the request block; the request
/// block's immediate dominator D every lane runs, which dominates every
/// export block, is not itself an export block, is not left by a way that
/// ends the program without it, and is not in a loop.
pub(crate) fn plan(
    p: &Program,
    export_blocks: &HashSet<usize>,
    alloc_req: u16,
) -> Result<Plan, &'static str> {
    let requests: Vec<(usize, usize)> = p
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(b, blk)| blk.insts.iter().enumerate().map(move |(i, inst)| (b, i, inst)))
        .filter(|(_, _, inst)| {
            inst.name() == "s_sendmsg"
                && matches!(inst.fields, Fields::Sopp { imm } if imm & 0xF == alloc_req)
        })
        .map(|(b, i, _)| (b, i))
        .collect();
    let &[(a, ri)] = &requests[..] else {
        return Err("requests");
    };
    let mut def: HashMap<Value, (usize, usize)> = HashMap::new();
    for (b, blk) in p.blocks.iter().enumerate() {
        for (i, inst) in blk.insts.iter().enumerate() {
            for &(_, w) in &inst.writes {
                def.insert(w, (b, i));
            }
        }
    }
    let inst_at = |(b, i): (usize, usize)| &p.blocks[b].insts[i];
    let scalar_src = |inst: &crate::ir::Inst, k: usize| -> Option<Value> {
        let Fields::Sop { src, .. } = &inst.fields else {
            return None;
        };
        match src.get(k)? {
            &Operand::Scalar { code, dwords: 1 } => inst.read(Reg::S(code)),
            _ => None,
        }
    };
    // A value through its plain copies.
    let moves = |mut v: Value| -> Value {
        for _ in 0..64 {
            match def.get(&v).map(|&s| inst_at(s)) {
                Some(inst) if inst.name() == "s_mov_b32" => match scalar_src(inst, 0) {
                    Some(w) => v = w,
                    None => break,
                },
                _ => break,
            }
        }
        v
    };
    let m0 = inst_at((a, ri)).read(Reg::S(M0)).ok_or(SHAPE)?;
    let or = def.get(&moves(m0)).map(|&s| inst_at(s)).ok_or(SHAPE)?;
    if or.name() != "s_or_b32" {
        return Err(SHAPE);
    }
    let sides = [scalar_src(or, 0).ok_or(SHAPE)?, scalar_src(or, 1).ok_or(SHAPE)?].map(&moves);
    let shifted = |v: Value| -> Option<Value> {
        let inst = def.get(&v).map(|&s| inst_at(s))?;
        let Fields::Sop { src, .. } = &inst.fields else {
            return None;
        };
        // The inline constant 12 (code 140) or the literal.
        let by_12 = matches!(
            src.get(1),
            Some(Operand::Const(140)) | Some(Operand::Literal(12))
        );
        (inst.name() == "s_lshl_b32" && by_12)
            .then(|| scalar_src(inst, 0))
            .flatten()
            .map(moves)
    };
    let (vertices, primitives) = match (shifted(sides[0]), shifted(sides[1])) {
        (None, Some(pr)) => (sides[0], pr),
        (Some(pr), None) => (sides[1], pr),
        _ => return Err(SHAPE),
    };
    // V and P: made outside the request block (not by its instructions, not
    // by its joins).
    let phis_a: HashSet<Value> = p.blocks[a].phis.iter().map(|phi| phi.value).collect();
    for v in [vertices, primitives] {
        if def.get(&v).is_some_and(|d| d.0 == a) || phis_a.contains(&v) {
            return Err(SHAPE);
        }
    }
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut index = vec![usize::MAX; p.blocks.len()];
    for (n, &b) in order.iter().enumerate() {
        index[b] = n;
    }
    let idom = crate::ir::idoms(&p.blocks, &order, &index);
    let d = idom[a];
    if d == usize::MAX || d == a {
        return Err("request in the entry");
    }
    // Every block reached from the entry without passing D.
    let without_d = reached(p, 0, d);
    if export_blocks.contains(&d) || export_blocks.iter().any(|&e| without_d[e]) {
        return Err("export not behind");
    }
    let ends = |b: usize| matches!(p.blocks[b].exit, Exit::End | Exit::Indirect);
    if d != 0 && (0..p.blocks.len()).any(|b| without_d[b] && ends(b)) {
        return Err("not every lane");
    }
    // D again from its own successors: a loop.
    let mut again = vec![false; p.blocks.len()];
    let mut stack: Vec<usize> = p.blocks[d].exit.successors().to_vec();
    while let Some(b) = stack.pop() {
        if b == d {
            return Err("in a loop");
        }
        if !std::mem::replace(&mut again[b], true) {
            stack.extend(p.blocks[b].exit.successors());
        }
    }
    Ok(Plan { block: d, vertices, primitives })
}

/// The blocks reached from `from` without entering `avoid` (`from` itself
/// counts unless it is `avoid`).
fn reached(p: &Program, from: usize, avoid: usize) -> Vec<bool> {
    let mut seen = vec![false; p.blocks.len()];
    if from == avoid {
        return seen;
    }
    let mut stack = vec![from];
    seen[from] = true;
    while let Some(b) = stack.pop() {
        for s in p.blocks[b].exit.successors() {
            if s != avoid && !seen[s] {
                seen[s] = true;
                stack.push(s);
            }
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fold::{Asm, int, sgpr};

    /// A branch to word `target`, its offset fixed after the program is laid out.
    fn branch(a: &mut Asm, fix: &mut Vec<(usize, usize)>, name: &str, target: usize) {
        fix.push((a.words.len(), target));
        a.sopp(name, 0);
    }

    fn finish(mut a: Asm, fix: Vec<(usize, usize)>) -> Vec<u32> {
        for (at, target) in fix {
            let imm = (target as i64 - (at as i64 + 1)) as u16;
            a.words[at] = (a.words[at] & 0xFFFF_0000) | u32::from(imm);
        }
        a.words
    }

    /// The console shape: entry -> D (the counts and the test a lane makes)
    /// -> the request block (the `s_sendmsg`) or a side block, both to the
    /// join; the join holds whatever `join` writes and ends the program.
    ///
    /// `counts`: `m0 = s0 | s1 << 12` (else `m0 = s0`); `request`: the
    /// request block sends the message (else it moves s2).
    fn shape(counts: bool, request: bool, join: &[u32]) -> Vec<u32> {
        let mut a = Asm::default();
        let mut fix = Vec::new();
        // entry: an unconditional branch to D
        branch(&mut a, &mut fix, "s_branch", 1);
        // D: the counts and the branch only thread 0 takes
        a.sop1("s_mov_b32", 0, int(3)); // s0 = 3 vertices
        a.sop1("s_mov_b32", 1, int(1)); // s1 = 1 primitive
        if counts {
            a.sop2("s_lshl_b32", 1, sgpr(1), int(12));
            a.sop2("s_or_b32", M0, sgpr(0), sgpr(1));
        } else {
            a.sop1("s_mov_b32", M0, sgpr(0));
        }
        a.sopc("s_cmp_eq_u32", sgpr(0), int(3));
        // The conditional branch and the side block, then the request block,
        // then the join: the word indices after these two branches are pushed.
        let cb = a.words.len();
        let request_at = cb + 2;
        let join_at = cb + 3;
        branch(&mut a, &mut fix, "s_cbranch_scc1", request_at);
        branch(&mut a, &mut fix, "s_branch", join_at);
        if request {
            a.sopp("s_sendmsg", 9);
        } else {
            a.sop1("s_mov_b32", 2, int(0));
        }
        a.words.extend_from_slice(join);
        finish(a, fix)
    }

    fn exports(blocks: &[usize]) -> HashSet<usize> {
        blocks.iter().copied().collect()
    }

    fn code(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn build(words: &[u32]) -> Program {
        crate::ir::build(&code(words), false, 16).unwrap()
    }

    /// The join block: the last block of [`shape`]'s layout.
    fn join_block(words: &[u32]) -> usize {
        build(words).blocks.len() - 1
    }

    /// The shape the console's compiler writes: one request, its `m0` the
    /// OR of a count and a count shifted by 12, made in D, which every path
    /// to the program's end passes and every export lies behind.
    #[test]
    fn a_counted_request_plans_the_call_before_it() {
        let words = shape(true, true, &[0xBF81_0000]);
        let p = build(&words);
        let plan = plan(&p, &exports(&[join_block(&words)]), 9).expect("the console's count shape");
        assert_eq!(plan.block, 1, "D is the block before the request's branch");
        assert_ne!(plan.vertices, plan.primitives);
        // The values are the two sides of the OR, made in D.
        let names: Vec<&str> = p.blocks[plan.block].insts.iter().map(|i| i.name()).collect();
        assert!(names.contains(&"s_or_b32"), "{names:?}");
    }

    /// No request at all: nothing names the counts, the maxima stay.
    #[test]
    fn a_program_without_a_request_keeps_the_maxima() {
        let words = shape(true, false, &[0xBF81_0000]);
        let p = build(&words);
        assert_eq!(plan(&p, &exports(&[join_block(&words)]), 9), Err("requests"));
    }

    /// Two requests: the console never writes it, and the block D would be
    /// taken from is ambiguous.
    #[test]
    fn two_requests_keep_the_maxima() {
        let mut join = Asm::default();
        join.sopp("s_sendmsg", 9);
        join.sopp("s_endpgm", 0);
        let words = shape(true, true, &join.words);
        let p = build(&words);
        assert_eq!(plan(&p, &exports(&[join_block(&words)]), 9), Err("requests"));
    }

    /// `m0` not the OR of the counts (`m0 = s0`): the shape is not the
    /// console's, the maxima stay.
    #[test]
    fn a_request_without_the_or_keeps_the_maxima() {
        let words = shape(false, true, &[0xBF81_0000]);
        let p = build(&words);
        assert_eq!(plan(&p, &exports(&[join_block(&words)]), 9), Err(SHAPE));
    }

    /// An export the request block does not dominate (here in the entry):
    /// the call at D's exit would come after a write, so the maxima stay.
    #[test]
    fn an_export_not_behind_the_request_block_keeps_the_maxima() {
        let words = shape(true, true, &[0xBF81_0000]);
        let p = build(&words);
        assert_eq!(plan(&p, &exports(&[0]), 9), Err("export not behind"));
    }

    /// A way out of the entry that does not pass D: a lane could end
    /// without the call, so the maxima stay.
    #[test]
    fn a_way_out_that_skips_the_count_block_keeps_the_maxima() {
        // The entry branches to D or to an end of its own; D makes the
        // counts and branches to the request or to a side block.
        let mut a = Asm::default();
        let mut fix = Vec::new();
        a.sopc("s_cmp_eq_u32", sgpr(0), int(1));
        branch(&mut a, &mut fix, "s_cbranch_scc1", 3);
        branch(&mut a, &mut fix, "s_branch", 12);
        a.sop1("s_mov_b32", 0, int(3));
        a.sop1("s_mov_b32", 1, int(1));
        a.sop2("s_lshl_b32", 1, sgpr(1), int(12));
        a.sop2("s_or_b32", M0, sgpr(0), sgpr(1));
        a.sopc("s_cmp_eq_u32", sgpr(0), int(3));
        branch(&mut a, &mut fix, "s_cbranch_scc1", 10);
        branch(&mut a, &mut fix, "s_branch", 11);
        a.sopp("s_sendmsg", 9);
        a.sopp("s_endpgm", 0);
        a.sopp("s_endpgm", 0);
        let words = finish(a, fix);
        let p = build(&words);
        // D is the request block's dominator; the other end is not behind it.
        assert_eq!(plan(&p, &HashSet::new(), 9), Err("not every lane"));
    }

    /// The switch: a test sets it for its thread only, and the guard
    /// restores what the thread had.
    #[test]
    fn a_test_sets_the_switch_for_its_thread_only() {
        with_mesh_exact(true, || assert!(mesh_exact()));
        with_mesh_exact(false, || assert!(!mesh_exact()));
        assert_eq!(TEST_MESH_EXACT.get(), None, "the guard restored the thread's own value");
    }
}
