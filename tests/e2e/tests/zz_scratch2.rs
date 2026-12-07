//! scratch: pre-funded PDA addresses (settlement escrow + kyc mint)
mod common;

use common::*;

const PROGRAM_ID: Address = address!("58sKC5UqKZrMrSj5bGoEdyfwbckm2CwvrHPDCbESoLJ6");
const SYSTEM_PROGRAM_ID: Address = address!("11111111111111111111111111111111");

const IX_INITIALIZE: [u8; 8] = [175, 175, 109, 31, 13, 152, 155, 237];
const IX_INITIATE_SETTLEMENT: [u8; 8] = [21, 206, 83, 9, 54, 135, 177, 194];

fn config_pda() -> Address {
    Address::find_program_address(&[b"config"], &PROGRAM_ID).0
}
fn vault_pda(trade_id: u64) -> Address {
    Address::find_program_address(&[b"settlement", &trade_id.to_le_bytes()], &PROGRAM_ID).0
}
fn escrow_pda(trade_id: u64) -> Address {
    Address::find_program_address(&[b"escrow", &trade_id.to_le_bytes()], &PROGRAM_ID).0
}

fn initialize_config(svm: &mut LiteSVM, payer: &Keypair) {
    let mut data = IX_INITIALIZE.to_vec();
    data.push(0);
    let ix = Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(config_pda(), false),
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(program_data_pda(PROGRAM_ID), false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        ],
        data,
    };
    send(svm, payer, &[ix]);
}

fn initiate(payer: &Keypair, mint: Address, custody: Address, trade_id: u64) -> Instruction {
    let mut data = IX_INITIATE_SETTLEMENT.to_vec();
    data.extend_from_slice(&trade_id.to_le_bytes());
    data.extend_from_slice(&1_000u64.to_le_bytes()); // settlement_slot
    data.extend_from_slice(&1_000u64.to_le_bytes()); // amount
    Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(vault_pda(trade_id), false),
            AccountMeta::new(custody, false),
            AccountMeta::new(escrow_pda(trade_id), false),
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(payer.pubkey(), false),
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new_readonly(PROGRAM_ID, false),
            AccountMeta::new_readonly(config_pda(), false),
            AccountMeta::new_readonly(TOKEN_PROGRAM_ID, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        ],
        data,
    }
}

fn world() -> (LiteSVM, Keypair, Address, Address) {
    let mut svm = LiteSVM::new();
    load_program(&mut svm, PROGRAM_ID, "settlement");
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), LAMPORTS).unwrap();
    set_upgrade_authority(&mut svm, PROGRAM_ID, payer.pubkey());
    initialize_config(&mut svm, &payer);
    let mint = Keypair::new().pubkey();
    create_mint(&mut svm, payer.pubkey(), mint, 6);
    let custody = Keypair::new().pubkey();
    create_token_account(&mut svm, custody, mint, payer.pubkey(), 1_000);
    (svm, payer, mint, custody)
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
fn settlement_control() {
    let (mut svm, payer, mint, custody) = world();
    svm.expire_blockhash();
    svm.warp_to_slot(10);
    send(&mut svm, &payer, &[initiate(&payer, mint, custody, 7)]);
    println!(
        "settlement control: initiate OK, escrow exists = {}",
        exists(&svm, escrow_pda(7))
    );
}

#[test]
fn settlement_prefunded_escrow() {
    let (mut svm, payer, mint, custody) = world();
    svm.expire_blockhash();
    svm.warp_to_slot(10);
    prefund(&mut svm, escrow_pda(7));
    send(&mut svm, &payer, &[initiate(&payer, mint, custody, 7)]);
    println!("settlement prefunded: initiate OK, escrow exists = {}", exists(&svm, escrow_pda(7)));
}

// ---------------------------------------------------------------------------
// kyc_gate: the fixed `[b"kyc_mint"]` PDA
// ---------------------------------------------------------------------------

const KYC_PROGRAM_ID: Address = address!("7Tqk6HWJcnEPAdNdRy4ZfqreaNuT9nqFSCLdnLCYnDK1");
const TOKEN_2022_ID: Address = address!("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb");
const IX_INITIALIZE_KYC_MINT: [u8; 8] = [9, 191, 40, 212, 165, 170, 113, 188];

fn kyc_config_pda() -> Address {
    Address::find_program_address(&[b"kyc-config"], &KYC_PROGRAM_ID).0
}

fn kyc_mint_pda() -> Address {
    Address::find_program_address(&[b"kyc-mint"], &KYC_PROGRAM_ID).0
}

fn kyc_init_ix(authority: Address) -> Instruction {
    Instruction {
        program_id: KYC_PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(kyc_config_pda(), false),
            AccountMeta::new(kyc_mint_pda(), false),
            AccountMeta::new(authority, true),
            AccountMeta::new_readonly(program_data_pda(KYC_PROGRAM_ID), false),
            AccountMeta::new_readonly(TOKEN_2022_ID, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        ],
        data: IX_INITIALIZE_KYC_MINT.to_vec(),
    }
}

fn kyc_world() -> (LiteSVM, Keypair) {
    let mut svm = LiteSVM::new();
    load_program(&mut svm, KYC_PROGRAM_ID, "kyc_gate");
    let authority = Keypair::new();
    svm.airdrop(&authority.pubkey(), LAMPORTS).unwrap();
    set_upgrade_authority(&mut svm, KYC_PROGRAM_ID, authority.pubkey());
    (svm, authority)
}

#[test]
fn kyc_control() {
    let (mut svm, authority) = kyc_world();
    send(&mut svm, &authority, &[kyc_init_ix(authority.pubkey())]);
    println!(
        "kyc control: mint initialized, exists = {}",
        exists(&svm, kyc_mint_pda())
    );
}

#[test]
fn kyc_prefunded_mint() {
    let (mut svm, authority) = kyc_world();
    prefund(&mut svm, kyc_mint_pda());
    send(&mut svm, &authority, &[kyc_init_ix(authority.pubkey())]);
    println!("kyc prefunded: initialize_kyc_mint OK, mint exists = {}", exists(&svm, kyc_mint_pda()));
}
