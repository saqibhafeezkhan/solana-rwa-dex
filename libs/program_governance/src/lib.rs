//! Shared governance helpers for the RWA DEX programs.
//!
//! Three things live here:
//!
//! * the **one-time-initializer guard** (L-7) below,
//! * the constants and bounds for the **two-step authority handshake** used by
//!   programs that replace the old single-step `set_authority`, and
//! * [`ensure_pda_account`] (W-1), the PDA-safe replacement for a hand-rolled
//!   `create_account`.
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
use anchor_lang::solana_program::{
    bpf_loader_upgradeable, program::invoke, program::invoke_signed, system_instruction,
};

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

/// Creates a program-owned PDA account of `space` bytes, **or adopts an address
/// somebody already funded** (W-1).
///
/// A PDA has no private key, so anybody can send it lamports before the program
/// ever creates it. `create_account` then refuses the address forever
/// (`SystemError::AccountAlreadyInUse`), and since nothing can close a
/// system-owned account with no data, the damage is permanent. That turned every
/// hand-rolled `create_account` over a publicly derivable address into a griefing
/// target: `kyc_gate`'s fixed `[b"kyc_mint"]`, a `transfer_hook` whitelist entry
/// and every `settlement` escrow. One lamport (the rent-exempt minimum, once the
/// runtime's post-transaction check runs) buys a permanent refusal.
///
/// Anchor's own `init` / `init_if_needed` already handle this for the accounts
/// they create; this is the same two-step dance for the accounts a program has to
/// create by hand because their size depends on state (a Token-2022 mint's
/// extensions, a per-trade escrow's mint).
///
/// The account must still be an **unallocated, system-owned** address: an address
/// that already carries data, or is already owned by another program, is refused
/// rather than silently reallocated. A caller that also has a *refresh* path (a
/// whitelist entry being rewritten) skips this call when the account is already
/// its own.
pub fn ensure_pda_account<'info>(
    system_program: &Pubkey,
    payer: &AccountInfo<'info>,
    account: &AccountInfo<'info>,
    owner: &Pubkey,
    space: usize,
    signer_seeds: &[&[&[u8]]],
) -> Result<()> {
    require_keys_eq!(
        *system_program,
        anchor_lang::system_program::ID,
        GovernanceError::Denied
    );
    require!(
        account.owner == &anchor_lang::system_program::ID && account.data_is_empty(),
        GovernanceError::NotCreatable
    );

    let rent = Rent::get()?.minimum_balance(space);
    if account.lamports() == 0 {
        // `create_account` needs the new account's signature, which only the PDA
        // can give.
        invoke_signed(
            &system_instruction::create_account(payer.key, account.key, rent, space as u64, owner),
            &[payer.clone(), account.clone()],
            signer_seeds,
        )?;
        return Ok(());
    }

    // The address is already funded, so `create_account` cannot be used. Top it
    // up to rent exemption (it may hold less, or more - either way the account
    // ends up rent-exempt and any surplus stays with it), then allocate and
    // assign, which the PDA signs for.
    let shortfall = rent.saturating_sub(account.lamports());
    if shortfall > 0 {
        invoke(
            &system_instruction::transfer(payer.key, account.key, shortfall),
            &[payer.clone(), account.clone()],
        )?;
    }
    invoke_signed(
        &system_instruction::allocate(account.key, space as u64),
        core::slice::from_ref(account),
        signer_seeds,
    )?;
    invoke_signed(
        &system_instruction::assign(account.key, owner),
        core::slice::from_ref(account),
        signer_seeds,
    )?;
    Ok(())
}

#[error_code]
pub enum GovernanceError {
    #[msg("Only the program's upgrade authority may perform this action")]
    Denied,
    #[msg("The PDA address is already in use and cannot be adopted")]
    NotCreatable,
}
