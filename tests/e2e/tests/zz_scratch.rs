//! scratch: pre-funded whitelist PDA
mod common;

use common::*;
use sha3::{Digest, Keccak256};

const PROGRAM_ID: Address = address!("fo9ANuG3MfLiiQcqipXLNaSoPoMyp4ArAzJtwNbhxNS");
const SYSTEM_PROGRAM_ID: Address = address!("11111111111111111111111111111111");

const IX_INITIALIZE: [u8; 8] = [175, 175, 109, 31, 13, 152, 155, 237];
const IX_UPDATE_ROOT: [u8; 8] = [58, 195, 57, 246, 116, 198, 170, 138];
const IX_SET_WHITELIST_ENTRY: [u8; 8] = [178, 251, 88, 181, 179, 221, 17, 4];
const IX_SET_WHITELIST_ENTRIES_BATCH: [u8; 8] = [41, 55, 7, 188, 255, 68, 245, 148];

fn config_pda(mint: Address) -> Address {
    Address::find_program_address(&[b"config", mint.as_ref()], &PROGRAM_ID).0
}

fn entry_pda(mint: Address, owner: Address) -> Address {
    Address::find_program_address(&[b"whitelist", mint.as_ref(), owner.as_ref()], &PROGRAM_ID).0
}

fn leaf_hash(owner: Address) -> [u8; 32] {
    let mut hasher = Keccak256::new();
    hasher.update([0u8]);
    hasher.update(owner.as_ref());
    hasher.finalize().into()
}

fn setup() -> (LiteSVM, Keypair, Address, Address) {
    let mut svm = LiteSVM::new();
    load_program(&mut svm, PROGRAM_ID, "transfer_hook");
    let authority = Keypair::new();
    svm.airdrop(&authority.pubkey(), LAMPORTS).unwrap();
    set_upgrade_authority(&mut svm, PROGRAM_ID, authority.pubkey());
    let mint = Keypair::new().pubkey();
    create_mint(&mut svm, authority.pubkey(), mint, 6);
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
    send(&mut svm, &authority, &[init]);

    let institution = Keypair::new().pubkey();
    let root = leaf_hash(institution);
    let mut data = IX_UPDATE_ROOT.to_vec();
    data.extend_from_slice(&root);
    send(
        &mut svm,
        &authority,
        &[Instruction {
            program_id: PROGRAM_ID,
            accounts: vec![
                AccountMeta::new_readonly(mint, false),
                AccountMeta::new(config_pda(mint), false),
                AccountMeta::new_readonly(authority.pubkey(), true),
            ],
            data,
        }],
    );
    (svm, authority, mint, institution)
}

fn single_ix(mint: Address, authority: Address, institution: Address) -> Instruction {
    let mut data = IX_SET_WHITELIST_ENTRY.to_vec();
    data.extend_from_slice(&0u32.to_le_bytes()); // empty proof, single-leaf tree
    Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(config_pda(mint), false),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(institution, false),
            AccountMeta::new(entry_pda(mint, institution), false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        ],
        data,
    }
}

fn batch_ix(mint: Address, authority: Address, institution: Address) -> Instruction {
    let mut data = IX_SET_WHITELIST_ENTRIES_BATCH.to_vec();
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(institution.as_ref());
    data.extend_from_slice(&0u32.to_le_bytes());
    Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new(config_pda(mint), false),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
            AccountMeta::new_readonly(institution, false),
            AccountMeta::new(entry_pda(mint, institution), false),
        ],
        data,
    }
}

fn prefund(svm: &mut LiteSVM, address: Address) {
    let griefer = Keypair::new();
    svm.airdrop(&griefer.pubkey(), LAMPORTS).unwrap();
    let mut data = 2u32.to_le_bytes().to_vec();
    data.extend_from_slice(&1_000_000u64.to_le_bytes());
    send(
        svm,
        &griefer,
        &[Instruction {
            program_id: SYSTEM_PROGRAM_ID,
            accounts: vec![
                AccountMeta::new(griefer.pubkey(), true),
                AccountMeta::new(address, false),
            ],
            data,
        }],
    );
}

#[test]
fn control_ungriefed() {
    let (mut svm, authority, mint, institution) = setup();
    send(&mut svm, &authority, &[single_ix(mint, authority.pubkey(), institution)]);
    println!("control: single OK, entry exists = {}", exists(&svm, entry_pda(mint, institution)));

    let (mut svm, authority, mint, institution) = setup();
    send(&mut svm, &authority, &[batch_ix(mint, authority.pubkey(), institution)]);
    println!("control: batch OK, entry exists = {}", exists(&svm, entry_pda(mint, institution)));
}

#[test]
fn griefed_single() {
    let (mut svm, authority, mint, institution) = setup();
    prefund(&mut svm, entry_pda(mint, institution));
    send(&mut svm, &authority, &[single_ix(mint, authority.pubkey(), institution)]);
    println!(
        "griefed: single OK, entry exists = {}",
        exists(&svm, entry_pda(mint, institution))
    );
}

#[test]
fn griefed_batch() {
    let (mut svm, authority, mint, institution) = setup();
    prefund(&mut svm, entry_pda(mint, institution));
    send(&mut svm, &authority, &[batch_ix(mint, authority.pubkey(), institution)]);
    println!(
        "griefed: batch OK, entry exists = {}",
        exists(&svm, entry_pda(mint, institution))
    );
}
