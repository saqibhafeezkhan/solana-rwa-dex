//! End-to-end tests for the `rwa_mint` program's fee-administration path.
//!
//! `create_rwa_mint` needs the hook/metadata extensions and is covered by the
//! TypeScript lifecycle; this suite pins `update_transfer_fee`, which had no
//! executed test in any layer. It builds a real Token-2022 mint carrying a
//! `TransferFeeConfig` and checks the extension bytes after the CPI.

mod common;

use common::*;

const PROGRAM_ID: Address = address!("5GbeJh4sySASsdH2zRdFX85LuXnu5y3rBkqhVi76Lzho");
const TOKEN_2022_ID: Address = address!("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb");

const IX_UPDATE_TRANSFER_FEE: [u8; 8] = [135, 106, 57, 77, 93, 247, 210, 158];
const IX_MINT_TO_BATCH: [u8; 8] = [8, 105, 63, 42, 4, 157, 119, 89];

const IX_TRANSFER_FEE_EXTENSION: u8 = 26;
const TRANSFER_FEE_INITIALIZE_CONFIG: u8 = 0;
const IX_INITIALIZE_MINT_2: u8 = 20;

/// Base account (165) + account type (1) + TLV header (4) + config value (108).
const FEE_MINT_LEN: usize = 165 + 1 + 4 + 108;
const TLV_OFFSET: usize = 166;
const EXTENSION_TRANSFER_FEE_CONFIG: u16 = 1;

/// Inside the config value: two optional authorities (32 each), the withheld
/// amount (8), the older fee (18), then the newer fee
/// (`epoch: u64`, `maximum_fee: u64`, `transfer_fee_basis_points: u16`).
const CONFIG_NEWER_FEE: usize = 32 + 32 + 8 + 18;
const NEWER_FEE_MAXIMUM: usize = CONFIG_NEWER_FEE + 8;
const NEWER_FEE_BPS: usize = CONFIG_NEWER_FEE + 16;

const OLD_BPS: u16 = 25;
const OLD_MAX: u64 = 1_000;
const NEW_BPS: u16 = 150;
const NEW_MAX: u64 = 5_000_000;

fn initialize_transfer_fee_config(mint: Address, authority: Address) -> Instruction {
    let mut data = vec![IX_TRANSFER_FEE_EXTENSION, TRANSFER_FEE_INITIALIZE_CONFIG];
    for _ in 0..2 {
        data.push(1); // COption::Some
        data.extend_from_slice(authority.as_ref());
    }
    data.extend_from_slice(&OLD_BPS.to_le_bytes());
    data.extend_from_slice(&OLD_MAX.to_le_bytes());
    Instruction {
        program_id: TOKEN_2022_ID,
        accounts: vec![
            AccountMeta::new(mint, false),
            AccountMeta::new_readonly(authority, true),
        ],
        data,
    }
}

fn initialize_mint_2(mint: Address, authority: Address) -> Instruction {
    let mut data = vec![IX_INITIALIZE_MINT_2];
    data.push(6);
    data.extend_from_slice(authority.as_ref());
    data.push(0);
    Instruction {
        program_id: TOKEN_2022_ID,
        accounts: vec![AccountMeta::new(mint, false)],
        data,
    }
}

/// Walk the mint's TLV entries to the `TransferFeeConfig` value.
fn transfer_fee_config_offset(data: &[u8]) -> usize {
    let mut at = TLV_OFFSET;
    while at + 4 <= data.len() {
        let kind = u16::from_le_bytes(data[at..at + 2].try_into().unwrap());
        let len = u16::from_le_bytes(data[at + 2..at + 4].try_into().unwrap()) as usize;
        let value = at + 4;
        if value + len > data.len() {
            break;
        }
        if kind == EXTENSION_TRANSFER_FEE_CONFIG {
            return value;
        }
        at = value + len;
    }
    panic!("the fixture mint carries no TransferFeeConfig");
}

/// A base Token-2022 mint, written directly so the test does not need the
/// factory's extensions.
fn create_token_2022_mint(svm: &mut LiteSVM, authority: Address, mint: Address) {
    let mut data = vec![0u8; 82];
    data[..4].copy_from_slice(&1u32.to_le_bytes()); // COption::Some(authority)
    data[4..36].copy_from_slice(authority.as_ref());
    data[44] = 6; // decimals
    data[45] = 1; // is_initialized
    set_raw_account(svm, mint, data, TOKEN_2022_ID);
}

/// A base Token-2022 token account owned by `owner`.
fn create_token_2022_account(
    svm: &mut LiteSVM,
    account: Address,
    mint: Address,
    owner: Address,
) {
    let mut data = vec![0u8; 165];
    data[..32].copy_from_slice(mint.as_ref());
    data[32..64].copy_from_slice(owner.as_ref());
    data[108] = 1; // AccountState::Initialized
    set_raw_account(svm, account, data, TOKEN_2022_ID);
}

fn mint_to_batch(mint: Address, authority: Address, destinations: &[(Address, u64)]) -> Instruction {
    let mut data = IX_MINT_TO_BATCH.to_vec();
    data.extend_from_slice(&(destinations.len() as u32).to_le_bytes());
    for (_, amount) in destinations {
        data.extend_from_slice(&amount.to_le_bytes());
    }
    Instruction {
        program_id: PROGRAM_ID,
        accounts: std::iter::once(AccountMeta::new(mint, false))
            .chain(std::iter::once(AccountMeta::new(authority, true)))
            .chain(std::iter::once(AccountMeta::new_readonly(TOKEN_2022_ID, false)))
            .chain(
                destinations
                    .iter()
                    .map(|(account, _)| AccountMeta::new(*account, false)),
            )
            .collect(),
        data,
    }
}

fn token_account_amount(svm: &LiteSVM, account: Address) -> u64 {
    u64_at(&data_of(svm, account), 64)
}

#[test]
fn mint_to_batch_credits_every_destination() {
    let mut svm = LiteSVM::new();
    load_program(&mut svm, PROGRAM_ID, "rwa_mint");
    let authority = Keypair::new();
    svm.airdrop(&authority.pubkey(), LAMPORTS).unwrap();

    let mint = Keypair::new().pubkey();
    create_token_2022_mint(&mut svm, authority.pubkey(), mint);

    let first_owner = Keypair::new().pubkey();
    let second_owner = Keypair::new().pubkey();
    let first = Keypair::new().pubkey();
    let second = Keypair::new().pubkey();
    create_token_2022_account(&mut svm, first, mint, first_owner);
    create_token_2022_account(&mut svm, second, mint, second_owner);

    send(
        &mut svm,
        &authority,
        &[mint_to_batch(
            mint,
            authority.pubkey(),
            &[(first, 100), (second, 250)],
        )],
    );

    assert_eq!(token_account_amount(&svm, first), 100);
    assert_eq!(token_account_amount(&svm, second), 250);

    // The whole batch is refused when an entry is bad: no partial mint.
    let duplicate = mint_to_batch(mint, authority.pubkey(), &[(first, 1), (first, 2)]);
    assert_eq!(
        send_error(&mut svm, &authority, &[duplicate]),
        6006, // DuplicateInBatch
    );
    assert_eq!(token_account_amount(&svm, first), 100);

    // An account list that does not match the amounts is refused too.
    let mut short = mint_to_batch(mint, authority.pubkey(), &[(first, 1), (second, 2)]);
    short.accounts.truncate(short.accounts.len() - 1);
    assert_eq!(
        send_error(&mut svm, &authority, &[short]),
        6002, // BatchAccountsMismatch
    );
}

#[test]
fn update_transfer_fee_changes_the_mint_extension() {
    let mut svm = LiteSVM::new();
    load_program(&mut svm, PROGRAM_ID, "rwa_mint");
    let authority = Keypair::new();
    svm.airdrop(&authority.pubkey(), LAMPORTS).unwrap();

    let mint = Keypair::new().pubkey();
    set_raw_account(&mut svm, mint, vec![0u8; FEE_MINT_LEN], TOKEN_2022_ID);
    send(
        &mut svm,
        &authority,
        &[
            initialize_transfer_fee_config(mint, authority.pubkey()),
            initialize_mint_2(mint, authority.pubkey()),
        ],
    );

    let data = data_of(&svm, mint);
    let config = transfer_fee_config_offset(&data);
    assert_eq!(u16_at(&data, config + NEWER_FEE_BPS), OLD_BPS);

    let mut data = IX_UPDATE_TRANSFER_FEE.to_vec();
    data.extend_from_slice(&NEW_BPS.to_le_bytes());
    data.extend_from_slice(&NEW_MAX.to_le_bytes());
    let update = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(mint, false),
            AccountMeta::new(authority.pubkey(), true),
            AccountMeta::new_readonly(TOKEN_2022_ID, false),
        ],
        data,
    };
    send(&mut svm, &authority, &[update]);

    let data = data_of(&svm, mint);
    let config = transfer_fee_config_offset(&data);
    assert_eq!(u16_at(&data, config + NEWER_FEE_BPS), NEW_BPS);
    assert_eq!(u64_at(&data, config + NEWER_FEE_MAXIMUM), NEW_MAX);
}

// -----------------------------------------------------------------------
// create_rwa_mint: program-controlled authorities (A-1)
// -----------------------------------------------------------------------

const IX_CREATE_RWA_MINT: [u8; 8] = [188, 26, 51, 144, 247, 196, 177, 250];
const IX_PROPOSE_TRANSFER_HOOK: [u8; 8] = [67, 198, 61, 169, 182, 121, 121, 47];
const IX_ACCEPT_TRANSFER_HOOK: [u8; 8] = [236, 3, 59, 121, 234, 38, 2, 59];

const EXTENSION_TRANSFER_HOOK: u16 = 14;
const EXTENSION_METADATA_POINTER: u16 = 18;
const EXTENSION_TOKEN_METADATA: u16 = 19;

fn rwa_authority_pda(mint: Address) -> Address {
    Address::find_program_address(&[b"rwa-authority", mint.as_ref()], &PROGRAM_ID).0
}

fn hook_proposal_pda(mint: Address) -> Address {
    Address::find_program_address(&[b"rwa-hook-proposal", mint.as_ref()], &PROGRAM_ID).0
}

fn borsh_string(data: &mut Vec<u8>, value: &str) {
    data.extend_from_slice(&(value.len() as u32).to_le_bytes());
    data.extend_from_slice(value.as_bytes());
}

fn create_rwa_mint_ix(
    mint: Address,
    authority: Address,
    hook_program: Address,
    delegate: Address,
    fee_authority: Address,
    name: &str,
    symbol: &str,
    uri: &str,
) -> Instruction {
    let mut data = IX_CREATE_RWA_MINT.to_vec();
    data.push(6); // decimals
    data.extend_from_slice(hook_program.as_ref());
    data.extend_from_slice(delegate.as_ref());
    data.extend_from_slice(fee_authority.as_ref());
    borsh_string(&mut data, name);
    borsh_string(&mut data, symbol);
    borsh_string(&mut data, uri);

    Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(mint, true),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(rwa_authority_pda(mint), false),
            AccountMeta::new_readonly(TOKEN_2022_ID, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        ],
        data,
    }
}

fn extension_value_offset(data: &[u8], extension: u16) -> Option<usize> {
    let mut at = TLV_OFFSET;
    while at + 4 <= data.len() {
        let kind = u16::from_le_bytes(data[at..at + 2].try_into().unwrap());
        let len = u16::from_le_bytes(data[at + 2..at + 4].try_into().unwrap()) as usize;
        let value = at + 4;
        if value + len > data.len() || (kind == 0 && len == 0) {
            return None;
        }
        if kind == extension {
            return Some(value);
        }
        at = value + len;
    }
    None
}

fn pubkey_at(data: &[u8], offset: usize) -> Address {
    Address::new_from_array(data[offset..offset + 32].try_into().unwrap())
}

/// The factory gives the hook, metadata pointer and metadata update authorities
/// to the per-mint PDA, so the issuer key that paid for the mint cannot repoint
/// the whitelist hook or rewrite the metadata by itself.
#[test]
fn create_rwa_mint_installs_program_controlled_authorities() {
    let mut svm = LiteSVM::new();
    load_program(&mut svm, PROGRAM_ID, "rwa_mint");
    let authority = Keypair::new();
    svm.airdrop(&authority.pubkey(), LAMPORTS).unwrap();

    let mint = Keypair::new();
    let hook_program = Address::new_unique();
    let delegate = Keypair::new().pubkey();
    let fee_authority = Keypair::new().pubkey();
    let rwa_authority = rwa_authority_pda(mint.pubkey());

    let create = create_rwa_mint_ix(
        mint.pubkey(),
        authority.pubkey(),
        hook_program,
        delegate,
        fee_authority,
        "RWA Note",
        "RWAN",
        "https://example.invalid/rwa.json",
    );
    send_with(&mut svm, &authority, &[&authority, &mint], &[create]);

    let data = data_of(&svm, mint.pubkey());
    let hook = extension_value_offset(&data, EXTENSION_TRANSFER_HOOK)
        .expect("the factory installs TransferHook");
    assert_eq!(pubkey_at(&data, hook), rwa_authority, "hook authority");
    assert_eq!(pubkey_at(&data, hook + 32), hook_program, "hook program");

    let pointer = extension_value_offset(&data, EXTENSION_METADATA_POINTER)
        .expect("the factory installs MetadataPointer");
    assert_eq!(
        pubkey_at(&data, pointer),
        rwa_authority,
        "metadata pointer authority"
    );

    let metadata = extension_value_offset(&data, EXTENSION_TOKEN_METADATA)
        .expect("the factory writes TokenMetadata");
    assert_eq!(
        pubkey_at(&data, metadata),
        rwa_authority,
        "metadata update authority"
    );
}

/// A hook change is a timelocked, upgrade-authority action; the issuer cannot
/// do it, and the new program only lands after the proposal's delay.
#[test]
fn transfer_hook_changes_are_timelocked_and_governed() {
    let mut svm = LiteSVM::new();
    load_program(&mut svm, PROGRAM_ID, "rwa_mint");
    let authority = Keypair::new();
    svm.airdrop(&authority.pubkey(), LAMPORTS).unwrap();
    set_upgrade_authority(&mut svm, PROGRAM_ID, authority.pubkey());

    let mint = Keypair::new();
    let first_hook = Address::new_unique();
    let create = create_rwa_mint_ix(
        mint.pubkey(),
        authority.pubkey(),
        first_hook,
        authority.pubkey(),
        authority.pubkey(),
        "RWA Note",
        "RWAN",
        "https://example.invalid/rwa.json",
    );
    send_with(&mut svm, &authority, &[&authority, &mint], &[create]);

    let new_hook = Address::new_unique();
    let mut propose_data = IX_PROPOSE_TRANSFER_HOOK.to_vec();
    propose_data.extend_from_slice(new_hook.as_ref());
    propose_data.extend_from_slice(&10u64.to_le_bytes());
    let propose = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(mint.pubkey(), false),
            AccountMeta::new(authority.pubkey(), true),
            AccountMeta::new(hook_proposal_pda(mint.pubkey()), false),
            AccountMeta::new_readonly(program_data_pda(PROGRAM_ID), false),
            AccountMeta::new_readonly(TOKEN_2022_ID, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        ],
        data: propose_data,
    };
    send(&mut svm, &authority, &[propose]);

    // The proposal is in its timelock.
    let accept = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(mint.pubkey(), false),
            AccountMeta::new(hook_proposal_pda(mint.pubkey()), false),
            AccountMeta::new_readonly(rwa_authority_pda(mint.pubkey()), false),
            AccountMeta::new(authority.pubkey(), true),
            AccountMeta::new_readonly(program_data_pda(PROGRAM_ID), false),
            AccountMeta::new_readonly(TOKEN_2022_ID, false),
        ],
        data: IX_ACCEPT_TRANSFER_HOOK.to_vec(),
    };
    assert_eq!(
        send_error(&mut svm, &authority, &[accept.clone()]),
        6012, // ProposalNotReady
    );

    let mut clock = svm.get_sysvar::<Clock>();
    clock.slot += 10;
    svm.set_sysvar(&clock);

    // Rebuild the accept instruction (the failed send consumed the earlier
    // one's blockhash, and `send` refreshes it anyway).
    send(&mut svm, &authority, &[accept]);
    let data = data_of(&svm, mint.pubkey());
    let hook = extension_value_offset(&data, EXTENSION_TRANSFER_HOOK).unwrap();
    assert_eq!(pubkey_at(&data, hook + 32), new_hook, "the hook changed");
    assert_eq!(pubkey_at(&data, hook), rwa_authority_pda(mint.pubkey()));
    assert!(
        svm.get_account(&hook_proposal_pda(mint.pubkey())).is_none(),
        "the proposal account is closed"
    );
}
