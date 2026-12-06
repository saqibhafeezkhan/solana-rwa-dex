//! Decoding the typed events the programs emit.
//!
//! An Anchor `#[event]` is written with `sol_log_data`, which the runtime puts
//! in the transaction log as `Program data: <base64>`. The payload is the
//! event's 8-byte discriminator — the first 8 bytes of
//! `sha256("event:<PascalCaseName>")` — followed by the borsh-serialized fields
//! in declaration order. There is no account and no self-CPI involved, so the
//! only way to see an event is to read the log, which is what these helpers do.
//!
//! The suites use them to assert what a transaction actually said, not just what
//! account state it left behind: a payload field named in the docs that the
//! program never fills, or fills with the wrong figure, is visible here and
//! nowhere else.
//!
//! Note that discriminators are keyed by event *name* alone: `clmm`, `dlmm` and
//! `maverick` all emit a `SwapExecuted` with three different payload layouts, so
//! a decoder has to know which program it is reading (see [`EventData`] and the
//! per-suite assertions).

// Every helper here is used by at least one suite; the attribute keeps the
// unused ones quiet in the suites that do not.
#![allow(dead_code)]

use sha2::{Digest, Sha256};
use solana_address::Address;

/// The prefix the runtime puts in front of a `sol_log_data` payload.
pub const PROGRAM_DATA_PREFIX: &str = "Program data: ";

/// Every event name in the protocol, so a log line can be attributed to an
/// event without the caller listing them. Kept in step with the `#[event]`
/// structs in `programs/*/src/lib.rs`; `docs/features.md` §5.5 is the catalog.
pub const EVENT_NAMES: &[&str] = &[
    // rwa_mint
    "MintCreated",
    "TokensMinted",
    "TokensTransferred",
    "TransferFeeUpdated",
    // transfer_hook
    "WhitelistInitialized",
    "RootUpdated",
    "PausedSet",
    "AuthorityUpdated",
    "ExtraAccountMetaListInitialized",
    "WhitelistEntrySet",
    "WhitelistEntryClosed",
    "TransferApproved",
    // kyc_gate
    "KycGateInitialized",
    "KycIssued",
    "KycRevoked",
    // oracle
    "OracleInitialized",
    "ObservationRecorded",
    "BreakerTripped",
    "BreakerBypassed",
    "BreakerBypassRefused",
    "BreakerCoveragePartial",
    "BreakerModeSet",
    "PoolUnpaused",
    "OracleOwnerUpdated",
    // settlement
    "ConfigInitialized",
    "HooksAuthorityUpdated",
    "TransferAgentUpdated",
    "ExpiryWindowUpdated",
    "AgentPolicyUpdated",
    "SettlementInitiated",
    "TradeSettled",
    "SettlementCancelled",
    "SettlementExpired",
    "SettlementClosed",
    "MintAgentSet",
    "MintAgentCleared",
    // hooks
    "SwapRouted",
    "HookAuthorityFunded",
    // AMMs
    "PoolInitialized",
    "BinArrayInitialized",
    "LiquidityAdded",
    "LiquidityRemoved",
    "FeesCollected",
    "SwapExecuted",
    "BinMoved",
    // twamm
    "OrderCreated",
    "VirtualOrdersExecuted",
    "ProceedsWithdrawn",
    "OrderCancelled",
    // order_book
    "BookInitialized",
    "OrderFilled",
    "OrderExpiredClosed",
];

/// The first 8 bytes of `sha256("event:<name>")`, which is what Anchor writes
/// ahead of an event's fields.
pub fn discriminator(name: &str) -> [u8; 8] {
    let digest = Sha256::digest(format!("event:{name}").as_bytes());
    let mut out = [0u8; 8];
    out.copy_from_slice(&digest[..8]);
    out
}

/// One event read out of a transaction log.
pub struct Event {
    /// The event's name, or `None` when the discriminator matches no event this
    /// harness knows about (a new event, added to a program but not here).
    pub name: Option<&'static str>,
    /// The fields, after the discriminator.
    pub data: Vec<u8>,
}

/// Every event in the log, in the order the transaction emitted them.
pub fn decode_events(logs: &[String]) -> Vec<Event> {
    logs.iter()
        .filter_map(|line| line.strip_prefix(PROGRAM_DATA_PREFIX))
        .filter_map(|payload| {
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, payload).ok()
        })
        .filter(|bytes| bytes.len() >= 8)
        .map(|bytes| {
            let (prefix, data) = bytes.split_at(8);
            Event {
                name: EVENT_NAMES
                    .iter()
                    .copied()
                    .find(|name| discriminator(name) == prefix),
                data: data.to_vec(),
            }
        })
        .collect()
}

/// The name of every event the transaction emitted, in log order — handy when a
/// test only cares that a write happened.
pub fn event_names(logs: &[String]) -> Vec<&'static str> {
    decode_events(logs)
        .into_iter()
        .filter_map(|event| event.name)
        .collect()
}

/// All payloads for `name`, in log order. Empty when the transaction never
/// emitted it.
pub fn events_named(logs: &[String], name: &str) -> Vec<EventData> {
    decode_events(logs)
        .into_iter()
        .filter(|event| event.name == Some(name))
        .map(|event| EventData {
            name: event.name.expect("filtered on the name"),
            bytes: event.data,
            offset: 0,
        })
        .collect()
}

/// The only payload for `name`. Panics — with the event names that *were*
/// emitted — when the transaction emitted a different number of them, because a
/// silent `None` would let an assertion pass by not running at all.
pub fn event(logs: &[String], name: &str) -> EventData {
    let mut found = events_named(logs, name);
    assert_eq!(
        found.len(),
        1,
        "expected exactly one {name} event, saw {:?}",
        event_names(logs)
    );
    found.pop().expect("checked above")
}

/// A borsh reader over one event's fields, bounds-checked like the account
/// `Reader` so a payload that is shorter than the struct fails loudly.
pub struct EventData {
    name: &'static str,
    bytes: Vec<u8>,
    offset: usize,
}

impl EventData {
    /// The event this came from.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Bytes left unread. A decoder that stops early leaves fields unread, which
    /// is how a test notices the layout it assumed is not the layout emitted.
    pub fn remaining(&self) -> usize {
        self.bytes.len() - self.offset
    }

    /// Asserts the whole payload was consumed, so field order and width are
    /// checked against the program rather than assumed.
    pub fn expect_fully_read(&self) {
        assert_eq!(
            self.remaining(),
            0,
            "{} left {} trailing bytes",
            self.name,
            self.remaining()
        );
    }

    fn take(&mut self, width: usize) -> &[u8] {
        assert!(
            self.offset + width <= self.bytes.len(),
            "{} payload too short: need {} bytes at {}, have {}",
            self.name,
            width,
            self.offset,
            self.bytes.len()
        );
        let slice = &self.bytes[self.offset..self.offset + width];
        self.offset += width;
        slice
    }

    pub fn u8(&mut self) -> u8 {
        self.take(1)[0]
    }

    pub fn bool(&mut self) -> bool {
        self.u8() != 0
    }

    pub fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.take(2).try_into().unwrap())
    }

    pub fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.take(4).try_into().unwrap())
    }

    pub fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.take(8).try_into().unwrap())
    }

    pub fn u128(&mut self) -> u128 {
        u128::from_le_bytes(self.take(16).try_into().unwrap())
    }

    pub fn i32(&mut self) -> i32 {
        i32::from_le_bytes(self.take(4).try_into().unwrap())
    }

    pub fn i64(&mut self) -> i64 {
        i64::from_le_bytes(self.take(8).try_into().unwrap())
    }

    pub fn pubkey(&mut self) -> Address {
        Address::new_from_array(self.take(32).try_into().unwrap())
    }

    /// A fixed `[u8; 64]`, as the Transfer Agent key is stored.
    pub fn bytes64(&mut self) -> [u8; 64] {
        self.take(64).try_into().unwrap()
    }
}
