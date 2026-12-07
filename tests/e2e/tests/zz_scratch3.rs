//! scratch: pre-funded kyc mint PDA
mod common;

use common::*;

const PROGRAM_ID: Address = address!("7Tqk6HWJcnEPAdNdRy4ZfqreaNuT9nqFSCLdnLCYnDK1");
const TOKEN_2022_ID: Address = address!("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb");
const SYSTEM_PROGRAM_ID: Address = address!("11111111111111111111111111111111");
const IX_INITIALIZE_KYC_MINT: [u8; 8] = [9, 191, 40, 212, 165, 170, 113, 188];

fn config_pda() -> Address {
    Address::find_program_address(&[b"kyc_config"], &PROGRAM_ID).0
}

fn kyc_mint_pda() -> Address {
    Address::find_program_address(&[b"kyc_mint"], &PROGRAM_ID).0
}

fn init_ix(authority: Address) -> Instruction {
    Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(config_pda(), false),
            AccountMeta::new(kyc_mint_pda(), false),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(program_data_pda(PROGRAM_ID), false),
            AccountMeta::new_readonly(TOKEN_2022_ID, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        ],
        data: IX_INITIALIZE_KYC_MINT.to_vec(),
    }
}

fn world() -> (LiteSVM, Keypair) {
    let mut svm = LiteSVM::new();
    load_program(&mut svm, PROGRAM_ID, "kyc_gate");
    let authority = Keypair::new();
    svm.airdrop(&authority.pubkey(), LAMPORTS).unwrap();
    set_upgrade_authority(&mut svm, PROGRAM_ID, authority.pubkey());
    (svm, authority)
}

#[test]
fn control() {
    let (mut svm, authority) = world();
    send(&mut svm, &authority, &[init_ix(authority.pubkey())]);
    println!("control: kyc mint initialized, exists = {}", exists(&svm, kyc_mint_pda()));
}

#[test]
fn prefunded_kyc_mint() {
    let (mut svm, authority) = world();

    // Anybody can send lamports to the fixed `[b"kyc_mint"]` PDA: its address is
    // derivable from the published program id before the gate is ever set up.
    let griefer = Keypair::new();
    svm.airdrop(&griefer.pubkey(), LAMPORTS).unwrap();
    let mut data = 2u32.to_le_bytes().to_vec();
    data.extend_from_slice(&1_000_000u64.to_le_bytes());
    send(
        &mut svm,
        &griefer,
        &[Instruction {
            program_id: SYSTEM_PROGRAM_ID,
            accounts: vec![
                AccountMeta::new(griefer.pubkey(), true),
                AccountMeta::new(kyc_mint_pda(), false),
            ],
            data,
        }],
    );

    let (code, logs) = send_error_logs(&mut svm, &authority, &[init_ix(authority.pubkey())]);
    println!("prefunded: initialize_kyc_mint refused with {code}\n{logs}");
}
