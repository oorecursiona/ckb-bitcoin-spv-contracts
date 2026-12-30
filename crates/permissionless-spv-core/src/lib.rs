//! Data structures and state transitions of the permissionless Bitcoin SPV client.
//!
//! This crate has no access to the CKB transaction. The type script loads the cells and the
//! witness, then calls [`create`], [`append`] or [`switch`] to get the expected new state.

#![no_std]

extern crate alloc;

mod chain;
mod error;
mod mmr;
mod pow;
mod transition;
mod types;

pub use chain::Chain;
pub use error::{Error, Result};
pub use mmr::Mmr;
pub use pow::{Network, HEADER_SIZE, RETARGET_INTERVAL};
pub use transition::{append, create, switch, Transition};
pub use types::{
    Context, Guard, Head, Rules, Snapshot, SpvTypeArgs, FORK_HEIGHTS_COUNT, MODE_SNAPSHOT,
    MODE_STATE, ROLE_GUARD, ROLE_HEAD, TIMES_COUNT,
};

pub type Hash = [u8; 32];
