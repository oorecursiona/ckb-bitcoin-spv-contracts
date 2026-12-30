use alloc::vec::Vec;

use ckb_hash::new_blake2b;

use crate::{Context, Error, Hash, Result};

// Leaves, nodes and roots are never confused with each other, since the prefixes are different.
const PREFIX_LEAF: u8 = 0;
const PREFIX_NODE: u8 = 1;
const PREFIX_ROOT: u8 = 2;

fn hash(parts: &[&[u8]]) -> Hash {
    let mut hasher = new_blake2b();
    for part in parts {
        hasher.update(part);
    }
    let mut result = [0; 32];
    hasher.finalize(&mut result);
    result
}

fn merge(left: &Hash, right: &Hash) -> Hash {
    hash(&[&[PREFIX_NODE], left, right])
}

/// A Merkle Mountain Range of the contexts of all blocks, starts from the checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mmr {
    leaves_count: u32,
    // From the highest to the lowest, one for each bit of the leaves count.
    peaks: Vec<Hash>,
}

impl Mmr {
    pub fn leaf(context: &Context) -> Hash {
        hash(&[&[PREFIX_LEAF], &context.to_bytes()])
    }

    pub fn new(leaves_count: u32, peaks: Vec<Hash>) -> Result<Self> {
        if peaks.len() == leaves_count.count_ones() as usize {
            Ok(Self {
                leaves_count,
                peaks,
            })
        } else {
            Err(Error::ProofIsMalformed)
        }
    }

    pub fn peaks(&self) -> &[Hash] {
        &self.peaks
    }

    pub fn push(&mut self, leaf: Hash) -> Result<()> {
        let next_count = self.leaves_count.checked_add(1).ok_or(Error::Overflow)?;
        let mut node = leaf;
        // Each trailing one is a peak which has the same height as the node.
        for _ in 0..self.leaves_count.trailing_ones() {
            let left = self.peaks.pop().ok_or(Error::Overflow)?;
            node = merge(&left, &node);
        }
        self.peaks.push(node);
        self.leaves_count = next_count;
        Ok(())
    }

    /// The root also commits to the count of leaves, so the shape of the tree is fixed.
    pub fn root(&self) -> Hash {
        let bagged = self
            .peaks
            .iter()
            .rev()
            .copied()
            .reduce(|right, left| merge(&left, &right))
            .unwrap_or_default();
        hash(&[&[PREFIX_ROOT], &self.leaves_count.to_le_bytes(), &bagged])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Defines the tree from top to bottom, without peaks.
    fn expected_root(leaves: &[Hash]) -> Hash {
        fn node(leaves: &[Hash]) -> Hash {
            if leaves.len() == 1 {
                return leaves[0];
            }
            // The left child is the largest perfect tree which leaves something to the right.
            let left = leaves.len().next_power_of_two() / 2;
            merge(&node(&leaves[..left]), &node(&leaves[left..]))
        }
        let count = (leaves.len() as u32).to_le_bytes();
        hash(&[&[PREFIX_ROOT], &count, &node(leaves)])
    }

    #[test]
    fn same_as_top_down_definition() {
        let leaves: Vec<Hash> = (0..70u8).map(|i| [i; 32]).collect();
        let mut mmr = Mmr::new(0, Vec::new()).unwrap();
        for (index, leaf) in leaves.iter().enumerate() {
            mmr.push(*leaf).unwrap();
            assert_eq!(mmr.root(), expected_root(&leaves[..=index]));
            // Recover from the peaks.
            let recovered = Mmr::new(index as u32 + 1, mmr.peaks().to_vec()).unwrap();
            assert_eq!(recovered, mmr);
        }
    }

    #[test]
    fn count_of_peaks_is_checked() {
        for (leaves_count, peaks_count) in [(0, 1), (1, 0), (2, 2), (3, 1), (7, 4)] {
            let peaks = [[0; 32]].repeat(peaks_count);
            assert_eq!(Mmr::new(leaves_count, peaks), Err(Error::ProofIsMalformed));
        }
    }

    #[test]
    fn root_commits_to_the_count() {
        let peaks = [[0; 32]].to_vec();
        let one = Mmr::new(1, peaks.clone()).unwrap();
        let two = Mmr::new(2, peaks).unwrap();
        assert_ne!(one.root(), two.root());
    }
}
