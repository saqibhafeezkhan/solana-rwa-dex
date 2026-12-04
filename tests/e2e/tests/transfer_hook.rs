//! End-to-end tests for the `transfer_hook` admin surface.
//!
//! `tests/ts/rwa-dex.ts` covers the hook as Token-2022 actually invokes it
//! (dual proofs during a transfer). This suite covers the instructions an
//! operator calls around that: the upgrade-authority-gated init, publishing a
//! root, writing an institution's entry, and closing it again.
//!
//! Every instruction is **per mint**: the config PDA is `[b"config", mint]` and
//! an entry is `[b"whitelist", mint, owner]`, so one hook deployment serves many
//! issuers without sharing a root or a pause flag.

mod common;

use common::*;
use sha3::{Digest, Keccak256};

const PROGRAM_ID: Address = address!("fo9ANuG3MfLiiQcqipXLNaSoPoMyp4ArAzJtwNbhxNS");
const SYSTEM_PROGRAM_ID: Address = address!("11111111111111111111111111111111");

const IX_INITIALIZE: [u8; 8] = [175, 175, 109, 31, 13, 152, 155, 237];
const IX_UPDATE_ROOT: [u8; 8] = [58, 195, 57, 246, 116, 198, 170, 138];
const IX_SET_WHITELIST_ENTRY: [u8; 8] = [178, 251, 88, 181, 179, 221, 17, 4];
const IX_CLOSE_WHITELIST_ENTRY: [u8; 8] = [71, 39, 46, 83, 231, 156, 154, 203];
const IX_SET_WHITELIST_ENTRIES_BATCH: [u8; 8] = [41, 55, 7, 188, 255, 68, 245, 148];
const IX_CLOSE_WHITELIST_ENTRIES_BATCH: [u8; 8] = [252, 107, 55, 230, 58, 152, 61, 193];
const IX_PUBLISH_ROOT: [u8; 8] = [50, 189, 35, 212, 180, 100, 87, 25];
const IX_SET_PAUSED: [u8; 8] = [91, 60, 125, 192, 176, 225, 166, 218];

const ERR_DUPLICATE_IN_BATCH: u32 = 6014;

/// `WhitelistEntry` layout: discriminator, owner, mint, depth, proof.
const ENTRY_OWNER: usize = 8;
const ENTRY_MINT: usize = 40;

/// `Config` layout: discriminator, authority, mint, root, bump, paused.
const CONFIG_MINT: usize = 40;
const CONFIG_ROOT: usize = 72;
const CONFIG_PAUSED: usize = 105;

fn config_pda(mint: Address) -> Address {
    Address::find_program_address(&[b"config", mint.as_ref()], &PROGRAM_ID).0
}

fn entry_pda(mint: Address, owner: Address) -> Address {
    Address::find_program_address(&[b"whitelist", mint.as_ref(), owner.as_ref()], &PROGRAM_ID).0
}

/// `keccak(0x00 || pubkey)`, the leaf the program folds.
fn leaf_hash(owner: Address) -> [u8; 32] {
    let mut hasher = Keccak256::new();
    hasher.update([0u8]);
    hasher.update(owner.as_ref());
    hasher.finalize().into()
}

fn parent_hash(left: [u8; 32], right: [u8; 32]) -> [u8; 32] {
    let (a, b) = if left <= right {
        (left, right)
    } else {
        (right, left)
    };
    let mut hasher = Keccak256::new();
    hasher.update([1u8]);
    hasher.update(a);
    hasher.update(b);
    hasher.finalize().into()
}

fn initialize_config(svm: &mut LiteSVM, authority: &Keypair, mint: Address) {
    create_mint(svm, authority.pubkey(), mint, 6);
    let init = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(authority.pubkey(), true),
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new(config_pda(mint), false),
            AccountMeta::new_readonly(program_data_pda(PROGRAM_ID), false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        ],
        data: IX_INITIALIZE.to_vec(),
    };
    send(svm, authority, &[init]);
}

fn update_root_ix(authority: &Keypair, mint: Address, root: [u8; 32]) -> Instruction {
    let mut data = IX_UPDATE_ROOT.to_vec();
    data.extend_from_slice(&root);
    Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new(config_pda(mint), false),
            AccountMeta::new_readonly(authority.pubkey(), true),
        ],
        data,
    }
}

/// Batch registration and delisting: both entries are written against the live
/// two-leaf tree, then both are closed in one authority transaction. Duplicate
/// owners are refused before any account is touched.
#[test]
fn batch_registers_and_closes_whitelist_entries() {
    let mut svm = LiteSVM::new();
    load_program(&mut svm, PROGRAM_ID, "transfer_hook");
    let authority = Keypair::new();
    svm.airdrop(&authority.pubkey(), LAMPORTS).unwrap();
    set_upgrade_authority(&mut svm, PROGRAM_ID, authority.pubkey());
    let mint = Keypair::new().pubkey();
    initialize_config(&mut svm, &authority, mint);

    let institution_a = Keypair::new().pubkey();
    let institution_b = Keypair::new().pubkey();
    let leaf_a = leaf_hash(institution_a);
    let leaf_b = leaf_hash(institution_b);
    let root = parent_hash(leaf_a, leaf_b);
    send(
        &mut svm,
        &authority,
        &[update_root_ix(&authority, mint, root)],
    );

    let entry_a = entry_pda(mint, institution_a);
    let entry_b = entry_pda(mint, institution_b);

    // A duplicate owner is a caller bug, not a retry.
    let mut duplicate_data = IX_SET_WHITELIST_ENTRIES_BATCH.to_vec();
    duplicate_data.extend_from_slice(&2u32.to_le_bytes());
    for _ in 0..2 {
        duplicate_data.extend_from_slice(institution_a.as_ref());
        duplicate_data.extend_from_slice(&1u32.to_le_bytes());
        duplicate_data.extend_from_slice(&leaf_b);
    }
    let duplicate = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(config_pda(mint), false),
            AccountMeta::new(authority.pubkey(), true),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
            AccountMeta::new_readonly(institution_a, false),
            AccountMeta::new(entry_a, false),
            AccountMeta::new_readonly(institution_a, false),
            AccountMeta::new(entry_a, false),
        ],
        data: duplicate_data,
    };
    assert_eq!(
        send_error(&mut svm, &authority, &[duplicate]),
        ERR_DUPLICATE_IN_BATCH
    );

    let mut data = IX_SET_WHITELIST_ENTRIES_BATCH.to_vec();
    data.extend_from_slice(&2u32.to_le_bytes());
    data.extend_from_slice(institution_a.as_ref());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&leaf_b);
    data.extend_from_slice(institution_b.as_ref());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&leaf_a);

    let set = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(config_pda(mint), false),
            AccountMeta::new(authority.pubkey(), true),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
            AccountMeta::new_readonly(institution_a, false),
            AccountMeta::new(entry_a, false),
            AccountMeta::new_readonly(institution_b, false),
            AccountMeta::new(entry_b, false),
        ],
        data,
    };
    send(&mut svm, &authority, &[set]);
    assert_eq!(
        address_at(&data_of(&svm, entry_a), ENTRY_OWNER),
        institution_a
    );
    assert_eq!(address_at(&data_of(&svm, entry_a), ENTRY_MINT), mint);
    assert_eq!(
        address_at(&data_of(&svm, entry_b), ENTRY_OWNER),
        institution_b
    );

    let before = svm.get_account(&authority.pubkey()).unwrap().lamports;
    let close = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(config_pda(mint), false),
            AccountMeta::new(authority.pubkey(), true),
            AccountMeta::new(entry_a, false),
            AccountMeta::new(entry_b, false),
        ],
        data: IX_CLOSE_WHITELIST_ENTRIES_BATCH.to_vec(),
    };
    send(&mut svm, &authority, &[close]);
    assert!(!exists(&svm, entry_a));
    assert!(!exists(&svm, entry_b));
    assert!(svm.get_account(&authority.pubkey()).unwrap().lamports > before);
}

#[test]
fn root_publication_entry_lifecycle_and_close() {
    let mut svm = LiteSVM::new();
    load_program(&mut svm, PROGRAM_ID, "transfer_hook");
    let authority = Keypair::new();
    svm.airdrop(&authority.pubkey(), LAMPORTS).unwrap();
    set_upgrade_authority(&mut svm, PROGRAM_ID, authority.pubkey());
    let mint = Keypair::new().pubkey();
    initialize_config(&mut svm, &authority, mint);
    assert!(exists(&svm, config_pda(mint)));
    assert_eq!(address_at(&data_of(&svm, config_pda(mint)), CONFIG_MINT), mint);

    // A single-member tree: the root is the institution's leaf and its proof is
    // empty. `update_root` rejects the zero root, so this is the live tree.
    let institution = Keypair::new().pubkey();
    let root = leaf_hash(institution);
    send(
        &mut svm,
        &authority,
        &[update_root_ix(&authority, mint, root)],
    );

    let entry = entry_pda(mint, institution);
    let mut data = IX_SET_WHITELIST_ENTRY.to_vec();
    data.extend_from_slice(&0u32.to_le_bytes()); // empty proof
    let set = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(config_pda(mint), false),
            AccountMeta::new(authority.pubkey(), true),
            AccountMeta::new_readonly(institution, false),
            AccountMeta::new(entry, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        ],
        data,
    };
    send(&mut svm, &authority, &[set]);
    assert_eq!(address_at(&data_of(&svm, entry), ENTRY_OWNER), institution);

    // A stranger cannot delist somebody else's entry...
    let stranger = Keypair::new();
    svm.airdrop(&stranger.pubkey(), LAMPORTS).unwrap();
    let close = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(config_pda(mint), false),
            AccountMeta::new(stranger.pubkey(), true),
            AccountMeta::new_readonly(institution, false),
            AccountMeta::new(entry, false),
        ],
        data: IX_CLOSE_WHITELIST_ENTRY.to_vec(),
    };
    send_error(&mut svm, &stranger, &[close]);
    assert!(exists(&svm, entry), "a refused close leaves the entry");

    // ...while the authority closes it and gets its rent back.
    let before = svm.get_account(&authority.pubkey()).unwrap().lamports;
    let close = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(config_pda(mint), false),
            AccountMeta::new(authority.pubkey(), true),
            AccountMeta::new_readonly(institution, false),
            AccountMeta::new(entry, false),
        ],
        data: IX_CLOSE_WHITELIST_ENTRY.to_vec(),
    };
    send(&mut svm, &authority, &[close]);
    assert!(!exists(&svm, entry));
    assert!(svm.get_account(&authority.pubkey()).unwrap().lamports > before);
}

/// The point of the per-mint config: two issuers share this hook deployment but
/// not a root, a pause flag or an authority. Pausing one mint must leave the
/// other trading, which is what a single `[b"config"]` PDA could not do.
#[test]
fn one_mints_pause_and_root_do_not_touch_another() {
    let mut svm = LiteSVM::new();
    load_program(&mut svm, PROGRAM_ID, "transfer_hook");
    let authority = Keypair::new();
    svm.airdrop(&authority.pubkey(), LAMPORTS).unwrap();
    set_upgrade_authority(&mut svm, PROGRAM_ID, authority.pubkey());

    let mint_a = Keypair::new().pubkey();
    let mint_b = Keypair::new().pubkey();
    initialize_config(&mut svm, &authority, mint_a);
    initialize_config(&mut svm, &authority, mint_b);

    assert_ne!(config_pda(mint_a), config_pda(mint_b));

    // Publish a root for A, with the pause applied atomically.
    let institution = Keypair::new().pubkey();
    let mut data = IX_PUBLISH_ROOT.to_vec();
    data.extend_from_slice(&leaf_hash(institution));
    data.push(1); // paused
    let publish = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new_readonly(mint_a, false),
            AccountMeta::new(config_pda(mint_a), false),
            AccountMeta::new_readonly(authority.pubkey(), true),
        ],
        data,
    };
    send(&mut svm, &authority, &[publish]);

    // A is paused with a live root...
    let config_a = data_of(&svm, config_pda(mint_a));
    assert!(bool_at(&config_a, CONFIG_PAUSED));
    assert_eq!(address_at(&config_a, CONFIG_MINT), mint_a);

    // ...B still has its own config, an empty root and no pause.
    let config_b = data_of(&svm, config_pda(mint_b));
    assert_eq!(address_at(&config_b, CONFIG_MINT), mint_b);
    assert!(!bool_at(&config_b, CONFIG_PAUSED));
    assert_eq!(&config_b[CONFIG_ROOT..CONFIG_ROOT + 32], &[0u8; 32]);

    // Pausing B is its own instruction and leaves A alone.
    let set_paused_b = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new_readonly(mint_b, false),
            AccountMeta::new(config_pda(mint_b), false),
            AccountMeta::new_readonly(authority.pubkey(), true),
        ],
        data: {
            // `set_paused(paused: bool)`
            let mut data = IX_SET_PAUSED.to_vec();
            data.push(0);
            data
        },
    };
    send(&mut svm, &authority, &[set_paused_b]);

    assert!(bool_at(&data_of(&svm, config_pda(mint_a)), CONFIG_PAUSED));
    assert!(!bool_at(&data_of(&svm, config_pda(mint_b)), CONFIG_PAUSED));
}
