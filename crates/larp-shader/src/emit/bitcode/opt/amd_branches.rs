//! Radeon driver workaround, from vodka v0.9.0 (GPL-3.0; there from iceboerg00/larp-amd 5414ec2 via
//! VGLALALA/vodka-rdna): `amdxc64.dll` can miscompile `br i1 (xor i1 c, true)`, which costs the
//! sun-shadow tile classifier `9991e29feaa26e3e` its direct light on whole 16x16 tiles. Only runs
//! on AMD hosts.

use super::{Module, Term};

impl Module {
    /// Makes conditional branches test the plain condition instead of its negation, swapping the two
    /// targets once per negation. The edges stay the same, and so do the phis' predecessors.
    pub(super) fn branch_on_plain_conditions(&mut self) -> bool {
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(mut c, mut t, mut f)) = self.blocks[b].term else {
                continue;
            };
            if t == f {
                continue;
            }
            // Bounded: unreachable blocks can hold definitions that refer to each other.
            for _ in 0..64 {
                let Some(inner) = self.bool_not(c) else { break };
                c = inner;
                std::mem::swap(&mut t, &mut f);
                changed = true;
            }
            self.blocks[b].term = Some(Term::CondBr(c, t, f));
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::emit::lower::TEST_HOST_AMD;
    use crate::emit::shader::Shader;

    /// A branch on `!(x == 7)` (`negations` times over) with a phi of both ways behind it: the
    /// condition as made, the two targets, the merge's phi and the module.
    fn diamond(negations: usize) -> (Shader, V, [usize; 2], V) {
        let mut s = Shader::new(true);
        let entry = s.entry;
        let row = s.m.i32(0);
        let x = s.op(entry, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[row]);
        let m = &mut s.m;
        let [then, other, merge] = std::array::from_fn(|_| m.new_block());
        let seven = m.i32(7);
        let plain = m.cmp(entry, pred::EQ, x, seven);
        let yes = m.bool(true);
        let cond = (0..negations).fold(plain, |c, _| m.bin(entry, Bin::Xor, c, yes));
        m.terminate(entry, Term::CondBr(cond, then, other));
        m.terminate(then, Term::Br(merge));
        m.terminate(other, Term::Br(merge));
        let ty = m.int(32);
        let phi = m.phi(merge, ty);
        let (one, two) = (m.i32(1), m.i32(2));
        m.set_phi(phi, vec![(one, then), (two, other)]);
        m.terminate(merge, Term::Ret);
        (s, plain, [then, other], phi)
    }

    fn branch(s: &Shader) -> (V, usize, usize) {
        let Some(Term::CondBr(c, t, f)) = s.m.blocks[s.entry].term else { panic!("conditional") };
        (c, t, f)
    }

    #[test]
    fn negated_branches_test_the_plain_condition_with_the_ways_swapped() {
        for negations in 0..4 {
            let (mut s, plain, [then, other], _) = diamond(negations);
            assert_eq!(s.m.branch_on_plain_conditions(), negations != 0);
            let ways = if negations % 2 == 0 { (then, other) } else { (other, then) };
            assert_eq!(branch(&s), (plain, ways.0, ways.1), "{negations} negations");
            s.m.verify_after("branch_on_plain_conditions");
            assert!(!s.m.branch_on_plain_conditions());
        }
    }

    #[test]
    fn cleanup_rewrites_negated_branches_only_on_amd() {
        for amd in [false, true] {
            let (mut s, plain, [then, other], _) = diamond(1);
            let was = TEST_HOST_AMD.replace(Some(amd));
            s.m.optimise_cleanup(FOLD);
            TEST_HOST_AMD.set(was);
            let (c, t, f) = branch(&s);
            assert_eq!(c == plain, amd);
            assert_eq!((t, f), if amd { (other, then) } else { (then, other) });
        }
    }
}
