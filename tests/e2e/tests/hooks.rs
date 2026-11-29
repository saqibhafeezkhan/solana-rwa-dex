//! End-to-end tests for the `hooks` program's own instruction surface.
//!
//! `order_book.rs` drives the routed path end to end (a fill that pays the hook
//! authority's custody account and calls `after_swap`, then a Transfer Agent
//! release). This suite drives `after_swap` **directly**, so the instruction's
//! own checks — the custody-ATA pin, the two settlement PDAs, the routed amount
//! — are asserted on their own error codes rather than through a fill that would
//! fail anyway. `fund_hook_authority` is covered here too, since it is the
//! operator instruction for the same PDA.

mod common;

use common::*;

const PROGRAM_ID: Address = address!("B5thQMyLNmPsgWVnsscaP4BFUMVW7QFwnufiJKq6Y1DA");

/// `sha256("global:fund_hook_authority")[..8]`.
const IX_FUND_HOOK_AUTHORITY: [u8; 8] = [123, 229, 110, 241, 87, 21, 50, 116];
/// `sha256("global:after_swap")[..8]`.
const IX_AFTER_SWAP: [u8; 8] = [235, 215, 232, 183, 152, 109, 5, 35];
/// `settlement::initialize`, `set_hooks_authority` — from `target/idl/settlement.json`.
const IX_SETTLEMENT_INITIALIZE: [u8; 8] = [175, 175, 109, 31, 13, 152, 155, 237];
const IX_SET_HOOKS_AUTHORITY: [u8; 8] = [44, 238, 216, 211, 196, 234, 134, 241];

/// The hooks program's own errors, in `ErrorCode`'s order.
const ERR_INVALID_SETTLEMENT_VAULT: u32 = 6001;
const ERR_INVALID_VAULT_TOKEN: u32 = 6002;
const ERR_INVALID_CUSTODY: u32 = 6004;
const ERR_INVALID_AMOUNT: u32 = 6005;

/// `SettlementVault` layout: discriminator, trade id, taker, mint, amount,
/// settlement slot, expiry slot, status.
const VAULT_TAKER: usize = 16;
const VAULT_MINT: usize = 48;
const VAULT_AMOUNT: usize = 80;
const VAULT_SETTLEMENT_SLOT: usize = 88;
const VAULT_EXPIRY_SLOT: usize = 96;
const VAULT_STATUS: usize = 104;
const STATUS_PENDING: u8 = 0;

/// The slot horizon a fresh settlement config applies (`EXPIRY_WINDOW_SLOTS`).
const DEFAULT_EXPIRY_WINDOW: u64 = 216_000;

fn settlement_config() -> Address {
    Address::find_program_address(&[b"config"], &SETTLEMENT_PROGRAM_ID).0
}

fn vault_pda(trade_id: u64) -> Address {
    Address::find_program_address(
        &[b"settlement", &trade_id.to_le_bytes()],
        &SETTLEMENT_PROGRAM_ID,
    )
    .0
}

fn escrow_pda(trade_id: u64) -> Address {
    Address::find_program_address(
        &[b"escrow", &trade_id.to_le_bytes()],
        &SETTLEMENT_PROGRAM_ID,
    )
    .0
}

fn settlement_initialize_ix(authority: Address) -> Instruction {
    let mut data = IX_SETTLEMENT_INITIALIZE.to_vec();
    data.push(1); // pools_require_gate: the hook authority is whitelisted below
    Instruction {
        program_id: SETTLEMENT_PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(settlement_config(), false),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(program_data_pda(SETTLEMENT_PROGRAM_ID), false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        ],
        data,
    }
}

fn set_hooks_authority_ix(authority: Address) -> Instruction {
    let mut data = IX_SET_HOOKS_AUTHORITY.to_vec();
    data.extend_from_slice(hook_authority_pda().as_ref());
    Instruction {
        program_id: SETTLEMENT_PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(settlement_config(), false),
            AccountMeta::new_readonly(authority, true),
        ],
        data,
    }
}

/// `after_swap(trade_id, settlement_slots, amount)`, signed by `signer`. The
/// taker is `signer` here; on a real routed fill it is the AMM's user or the
/// order's maker, and `after_swap` does not require the signature.
fn after_swap_ix(
    signer: Address,
    mint: Address,
    custody: Address,
    vault: Address,
    escrow: Address,
    trade_id: u64,
    settlement_slots: u64,
    amount: u64,
) -> Instruction {
    let mut data = IX_AFTER_SWAP.to_vec();
    data.extend_from_slice(&trade_id.to_le_bytes());
    data.extend_from_slice(&settlement_slots.to_le_bytes());
    data.extend_from_slice(&amount.to_le_bytes());

    Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(hook_authority_pda(), false),
            AccountMeta::new_readonly(signer, true),
            AccountMeta::new(custody, false),
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new(vault, false),
            AccountMeta::new(escrow, false),
            AccountMeta::new_readonly(settlement_config(), false),
            AccountMeta::new_readonly(SETTLEMENT_PROGRAM_ID, false),
            AccountMeta::new_readonly(TOKEN_PROGRAM_ID, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        ],
        data,
    }
}

struct World {
    svm: LiteSVM,
    /// The swap's signer, and the taker the vault records.
    caller: Keypair,
    mint: Address,
    /// The hook authority's ATA for `mint`: the only account `after_swap` will
    /// move value out of.
    custody: Address,
}

/// A hook + clearinghouse fixture: a gated settlement config that whitelists the
/// hook authority, a funded hook authority (it pays the vault's rent), and a
/// custody account holding the swap output.
fn world() -> World {
    let mut svm = LiteSVM::new();
    load_program(&mut svm, PROGRAM_ID, "hooks");
    load_program(&mut svm, SETTLEMENT_PROGRAM_ID, "settlement");

    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 100_000_000_000).unwrap();
    set_upgrade_authority(&mut svm, SETTLEMENT_PROGRAM_ID, payer.pubkey());

    send(
        &mut svm,
        &payer,
        &[
            settlement_initialize_ix(payer.pubkey()),
            set_hooks_authority_ix(payer.pubkey()),
        ],
    );
    // The hook authority is the rent payer for every routed vault and escrow.
    svm.airdrop(&hook_authority_pda(), LAMPORTS).unwrap();

    let mint = Keypair::new().pubkey();
    create_mint(&mut svm, payer.pubkey(), mint, 6);

    let caller = Keypair::new();
    svm.airdrop(&caller.pubkey(), LAMPORTS).unwrap();

    let custody = associated_token_address(hook_authority_pda(), mint);
    create_token_account(&mut svm, custody, mint, hook_authority_pda(), 1_000);

    World {
        svm,
        caller,
        mint,
        custody,
    }
}

/// The settlement program's `init` needs its vault and escrow addresses to exist
/// as empty system-owned accounts, so a test can address them before the CPI
/// creates them.
fn reserve(vm: &mut LiteSVM, address: Address) {
    vm.set_account(
        address,
        Account {
            lamports: 0,
            data: vec![],
            owner: SYSTEM_PROGRAM_ID,
            executable: false,
            rent_epoch: 0,
        },
    )
    .unwrap();
}

#[test]
fn fund_hook_authority_moves_lamports_into_the_pda() {
    let mut svm = LiteSVM::new();
    load_program(&mut svm, PROGRAM_ID, "hooks");
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), LAMPORTS).unwrap();

    let hook_authority = hook_authority_pda();
    assert!(!exists(&svm, hook_authority), "the PDA starts empty");

    let amount = 12_345_678u64;
    let mut data = IX_FUND_HOOK_AUTHORITY.to_vec();
    data.extend_from_slice(&amount.to_le_bytes());
    let fund = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(hook_authority, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        ],
        data,
    };
    let before = svm.get_account(&payer.pubkey()).unwrap().lamports;
    send(&mut svm, &payer, &[fund]);

    assert_eq!(svm.get_account(&hook_authority).unwrap().lamports, amount);
    assert!(svm.get_account(&payer.pubkey()).unwrap().lamports < before);
}

#[test]
fn after_swap_escrows_the_custody_output_for_the_named_taker() {
    let mut w = world();
    let trade_id = 42;
    let vault = vault_pda(trade_id);
    let escrow = escrow_pda(trade_id);
    reserve(&mut w.svm, vault);
    reserve(&mut w.svm, escrow);

    let slot_before = w.svm.get_sysvar::<Clock>().slot;
    let ix = after_swap_ix(
        w.caller.pubkey(),
        w.mint,
        w.custody,
        vault,
        escrow,
        trade_id,
        100,
        400,
    );
    send(&mut w.svm, &w.caller, &[ix]);

    // The output left custody and landed in the program-created escrow.
    assert_eq!(token_balance(&w.svm, w.custody), 600);
    assert_eq!(token_balance(&w.svm, escrow), 400);

    // The vault records what the routed trade said, not what the caller did.
    let recorded = data_of(&w.svm, vault);
    assert_eq!(
        address_at(&recorded, VAULT_TAKER),
        w.caller.pubkey(),
        "the taker is bound into the Transfer Agent's message"
    );
    assert_eq!(address_at(&recorded, VAULT_MINT), w.mint);
    assert_eq!(u64_at(&recorded, VAULT_AMOUNT), 400);
    assert_eq!(
        u64_at(&recorded, VAULT_SETTLEMENT_SLOT),
        slot_before + 100,
        "the hook computes the T+N slot from the clock"
    );
    assert_eq!(
        u64_at(&recorded, VAULT_EXPIRY_SLOT),
        slot_before + 100 + DEFAULT_EXPIRY_WINDOW,
        "and the deadline comes from the config's window"
    );
    assert_eq!(u8_at(&recorded, VAULT_STATUS), STATUS_PENDING);
}

#[test]
fn after_swap_refuses_a_foreign_custody_account_or_misaddressed_pdas() {
    let mut w = world();
    let trade_id = 7;
    let vault = vault_pda(trade_id);
    let escrow = escrow_pda(trade_id);
    reserve(&mut w.svm, vault);
    reserve(&mut w.svm, escrow);

    // A token account of the right mint and the right balance, but owned by the
    // caller rather than by the hook authority: the pin is the ATA derivation,
    // not merely "an account holding the mint".
    let foreign = Keypair::new().pubkey();
    create_token_account(&mut w.svm, foreign, w.mint, w.caller.pubkey(), 1_000);
    let ix = after_swap_ix(
        w.caller.pubkey(),
        w.mint,
        foreign,
        vault,
        escrow,
        trade_id,
        100,
        400,
    );
    assert_eq!(
        send_error(&mut w.svm, &w.caller, &[ix]),
        ERR_INVALID_CUSTODY
    );
    assert_eq!(
        token_balance(&w.svm, w.custody),
        1_000,
        "nothing moved out of the real custody account"
    );

    // A vault address that is not `[b"settlement", trade_id]`.
    let ix = after_swap_ix(
        w.caller.pubkey(),
        w.mint,
        w.custody,
        vault_pda(trade_id + 1),
        escrow,
        trade_id,
        100,
        400,
    );
    assert_eq!(
        send_error(&mut w.svm, &w.caller, &[ix]),
        ERR_INVALID_SETTLEMENT_VAULT
    );

    // The right vault, but the escrow of another trade. The hook pins this one
    // by derivation because the account does not exist until the CPI creates it.
    let ix = after_swap_ix(
        w.caller.pubkey(),
        w.mint,
        w.custody,
        vault,
        escrow_pda(trade_id + 1),
        trade_id,
        100,
        400,
    );
    assert_eq!(
        send_error(&mut w.svm, &w.caller, &[ix]),
        ERR_INVALID_VAULT_TOKEN
    );
    assert_eq!(token_balance(&w.svm, w.custody), 1_000);
    assert!(!exists(&w.svm, vault), "no vault was created");
}

#[test]
fn after_swap_refuses_an_empty_or_oversized_amount() {
    let mut w = world();
    let trade_id = 8;
    let vault = vault_pda(trade_id);
    let escrow = escrow_pda(trade_id);
    reserve(&mut w.svm, vault);
    reserve(&mut w.svm, escrow);

    for amount in [0u64, 1_001] {
        let ix = after_swap_ix(
            w.caller.pubkey(),
            w.mint,
            w.custody,
            vault,
            escrow,
            trade_id,
            100,
            amount,
        );
        assert_eq!(
            send_error(&mut w.svm, &w.caller, &[ix]),
            ERR_INVALID_AMOUNT,
            "amount {amount} must be refused: 0 is not a trade, and the custody \
             account holds 1 000"
        );
    }

    // The custody balance is intact and no vault exists for the trade.
    assert_eq!(token_balance(&w.svm, w.custody), 1_000);
    assert!(!exists(&w.svm, vault));
}
