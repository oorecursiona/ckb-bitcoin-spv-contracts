use alloc::vec::Vec;

use primitive_types::U256;

use crate::{Chain, Context, Error, Guard, Hash, Head, Mmr, Network, Result, Rules, HEADER_SIZE};

/// The result of submitting headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    pub head: Head,
    /// The greatest time of the submitted headers.
    pub max_time: u32,
}

/// Calculates the initial state of an instance.
pub fn create(rules: &Rules) -> Result<(Head, Guard)> {
    let network = Network::try_from(rules.network)?;
    // Otherwise, no header could be appended.
    network
        .target(rules.checkpoint.bits)?
        .ok_or(Error::CheckpointIsInvalid)?;
    let mut history = Mmr::new(0, Vec::new())?;
    history.push(Mmr::leaf(&rules.checkpoint))?;
    let head = Head {
        generation: 0,
        context: rules.checkpoint.clone(),
        history_root: history.root(),
    };
    let guard = Guard {
        generation: 0,
        recent_fork_heights: Default::default(),
    };
    Ok((head, guard))
}

/// Appends headers to the tip.
///
/// The proof is the concatenation of:
/// - the peaks of the history of the current head;
/// - the new headers.
pub fn append(rules: &Rules, head: &Head, proof: &[u8]) -> Result<Transition> {
    let blocks_count = blocks_since_checkpoint(rules, &head.context)?
        .checked_add(1)
        .ok_or(Error::Overflow)?;
    let (peaks, headers) = take_hashes(proof, blocks_count.count_ones())?;
    let history = Mmr::new(blocks_count, peaks)?;
    if history.root() != head.history_root {
        return Err(Error::HistoryRootNotMatched);
    }

    let network = Network::try_from(rules.network)?;
    let mut chain = Chain::new(network, head.context.clone(), history)?;
    let (_, max_time) = push_headers(&mut chain, headers)?;
    Ok(Transition {
        head: head_of(&chain, head.generation),
        max_time,
    })
}

/// Switches to another chain, which has more work than the current one.
///
/// The proof is the concatenation of:
/// - the context of the fork block, which is the last common block of both chains;
/// - the peaks of the history before the fork block;
/// - the leaves of the current chain after the fork block;
/// - the headers of the new chain after the fork block.
pub fn switch(
    rules: &Rules,
    head: &Head,
    guard: &Guard,
    proof: &[u8],
) -> Result<(Transition, Guard)> {
    if head.generation != guard.generation {
        return Err(Error::GenerationNotMatched);
    }
    if proof.len() < Context::SIZE {
        return Err(Error::ProofIsMalformed);
    }
    let (fork, proof) = proof.split_at(Context::SIZE);
    let fork = Context::from_slice(fork)?;

    let blocks_before_fork = blocks_since_checkpoint(rules, &fork)?;
    // The current chain has at least one block after the fork block.
    let old_blocks_count = head
        .context
        .height
        .checked_sub(fork.height)
        .filter(|count| *count > 0)
        .ok_or(Error::ForkHeightIsOutOfRange)?;
    let (peaks, proof) = take_hashes(proof, blocks_before_fork.count_ones())?;
    let (old_leaves, headers) = take_hashes(proof, old_blocks_count)?;

    // The fork block, and all blocks after it, are in the current chain.
    let mut history = Mmr::new(blocks_before_fork, peaks)?;
    history.push(Mmr::leaf(&fork))?;
    let mut old_history = history.clone();
    for leaf in &old_leaves {
        old_history.push(*leaf)?;
    }
    if old_history.root() != head.history_root {
        return Err(Error::HistoryRootNotMatched);
    }

    let fork_height = fork.height;
    let network = Network::try_from(rules.network)?;
    let mut chain = Chain::new(network, fork, history)?;
    let (first_leaf, max_time) = push_headers(&mut chain, headers)?;
    // A leaf only depends on the fork block and the header, so different leaves are different
    // blocks.
    if old_leaves.first() == Some(&first_leaf) {
        return Err(Error::ForkNotFound);
    }
    if chain.chainwork() <= U256::from_little_endian(&head.context.chainwork) {
        return Err(Error::ChainworkIsNotGreater);
    }

    let generation = head.generation.checked_add(1).ok_or(Error::Overflow)?;
    let new_guard = {
        let mut recent_fork_heights = guard.recent_fork_heights;
        recent_fork_heights.rotate_left(1);
        if let Some(last) = recent_fork_heights.last_mut() {
            *last = fork_height;
        }
        Guard {
            generation,
            recent_fork_heights,
        }
    };
    let transition = Transition {
        head: head_of(&chain, generation),
        max_time,
    };
    Ok((transition, new_guard))
}

fn blocks_since_checkpoint(rules: &Rules, context: &Context) -> Result<u32> {
    context
        .height
        .checked_sub(rules.checkpoint.height)
        .ok_or(Error::ForkHeightIsOutOfRange)
}

fn head_of(chain: &Chain, generation: u64) -> Head {
    Head {
        generation,
        context: chain.tip().clone(),
        history_root: chain.history().root(),
    }
}

fn take_hashes(slice: &[u8], count: u32) -> Result<(Vec<Hash>, &[u8])> {
    let size = (count as usize).checked_mul(32).ok_or(Error::Overflow)?;
    if slice.len() < size {
        return Err(Error::ProofIsMalformed);
    }
    let (hashes, rest) = slice.split_at(size);
    let hashes = hashes
        .chunks_exact(32)
        .map(|hash| hash.try_into().map_err(|_| Error::ProofIsMalformed))
        .collect::<Result<_>>()?;
    Ok((hashes, rest))
}

/// Returns the leaf of the first header, and the greatest time.
fn push_headers(chain: &mut Chain, headers: &[u8]) -> Result<(Hash, u32)> {
    if headers.is_empty() {
        return Err(Error::HeadersAreMissing);
    }
    if headers.len() % HEADER_SIZE != 0 {
        return Err(Error::HeadersAreMalformed);
    }
    let mut first_leaf = None;
    let mut max_time = 0;
    for header in headers.chunks_exact(HEADER_SIZE) {
        let header = header.try_into().map_err(|_| Error::HeadersAreMalformed)?;
        let leaf = chain.push(header)?;
        first_leaf.get_or_insert(leaf);
        max_time = max_time.max(chain.tip().time());
    }
    let first_leaf = first_leaf.ok_or(Error::HeadersAreMissing)?;
    Ok((first_leaf, max_time))
}
