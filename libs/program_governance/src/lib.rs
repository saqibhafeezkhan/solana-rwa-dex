//! Shared governance helpers for the RWA DEX programs.
//!
//! Two things live here:
//!
//! * the **one-time-initializer guard** (L-7) below, and
//! * the constants and bounds for the **two-step authority handshake** used by
//!   programs that replace the old single-step `set_authority`.
//!
//! The handshake account itself is declared in each program (it is an Anchor
//! account owned by that program, and the `#[account]` derive needs the
//! program's own `declare_id!`), but every program uses the same seed, the same
//! layout and the same delay bound so clients can treat rotation uniformly.
//!
//! ## Shared one-time-initializer guard (L-7)
//!
//! `transfer_hook`, `kyc_gate` and `settlement` each restrict their one-time
//! privileged setup to the program's own upgrade authority. The check used to
//! be three byte-identical copies; this crate is the single copy they all call.
//!
//! The layout it parses is the loader's stable bincode `UpgradeableLoaderState`:
//! a 4-byte variant tag (`ProgramData` == 3), an 8-byte slot, then the
//! `Option<Pubkey>` upgrade authority (1-byte tag, 32-byte key) — 45 bytes in
//! all, which is the length the loader itself documents
//! (`size_of_programdata_metadata`).

use anchor_lang::prelude::*;
use anchor_lang::solana_program::bpf_loader_upgradeable;

/// The `ProgramData` PDA of `program_id` must carry `signer` as its upgrade
/// authority. Every failure collapses onto the caller's `UnauthorizedInitializer`
/// variant so the programs keep their own error enums at the boundary.
/// Seed of the `PendingAuthority` PDA: one pending rotation per program, at
/// `[b"pending-authority"]`.
pub const PENDING_AUTHORITY_SEED: &[u8] = b"pending-authority";

/// Longest accepted timelock, in slots (~10 days at 2.5 slots/s). A proposal
/// with a longer delay is refused rather than stored, so a typo cannot lock the
/// role behind a decade-long wait that would have to be cancelled to undo.
pub const MAX_DELAY_SLOTS: u64 = 2_160_000;

/// `PendingAuthority` body size, without the discriminator: the incoming key,
/// the slot it may accept from, and its bump. Every program's struct declares
/// these fields in this order with this size.
pub const PENDING_AUTHORITY_BODY_LEN: usize = 32 + 8 + 1;

/// The slot a proposal with `delay_slots` becomes acceptable at. Returns `None`
/// on overflow, which a caller maps to its own `DelayTooLong` error.
pub fn effective_slot(now_slot: u64, delay_slots: u64) -> Option<u64> {
    now_slot.checked_add(delay_slots)
}

pub fn require_upgrade_authority(
    program_id: &Pubkey,
    program_data: &UncheckedAccount,
    signer: &Pubkey,
) -> Result<()> {
    let (expected, _) =
        Pubkey::find_program_address(&[program_id.as_ref()], &bpf_loader_upgradeable::id());
    require_keys_eq!(program_data.key(), expected, GovernanceError::Denied);
    require_keys_eq!(
        *program_data.owner,
        bpf_loader_upgradeable::id(),
        GovernanceError::Denied
    );

    let data = program_data.try_borrow_data()?;
    require!(data.len() >= 45, GovernanceError::Denied);
    require!(
        u32::from_le_bytes(data[0..4].try_into().unwrap()) == 3,
        GovernanceError::Denied
    );
    // `None` (tag 0) means the program can no longer be upgraded; a keyless
    // authority cannot be proven, so initialization stays closed.
    require!(data[12] == 1, GovernanceError::Denied);
    let authority = Pubkey::new_from_array(data[13..45].try_into().unwrap());
    require_keys_eq!(authority, *signer, GovernanceError::Denied);
    Ok(())
}

#[error_code]
pub enum GovernanceError {
    #[msg("Only the program's upgrade authority may perform this action")]
    Denied,
}
