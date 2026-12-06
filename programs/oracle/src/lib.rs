//! # TWAP Oracle & Circuit Breaker
//!
//! This program stores historical price observations for a pool.
//! It provides two main functions:
//! 1. `get_twap`: Calculates the time-weighted average price over a window.
//! 2. `check_deviation`: Compares the current price to the TWAP. If the
//!    deviation exceeds the allowed threshold, it reverts (tripping the circuit breaker).
//!
//! This is critical for RWA tokens, which should never experience massive
//! flash-loan style price swings.

use anchor_lang::prelude::*;

declare_id!("4ENC2RRJGUhttqMvqztBBFtP7dn3cvMQZvgfBG1pmFoj");

/// Number of historical observations to store in the ring buffer.
/// 100 observations allow for flexible TWAP windows.
pub const OBSERVATION_COUNT: usize = 100;

/// Circuit-breaker TWAP window used by `check_deviation` (30 minutes).
pub const DEVIATION_WINDOW_SECONDS: u32 = 1800;

/// Smallest covered window that still counts as a comparable average when the
/// ring buffer cannot reach back the full `DEVIATION_WINDOW_SECONDS` (e.g. a
/// pool that swaps more than 100 times in 30 minutes, or one that just came
/// back from a long quiet period). Below this the breaker has no usable price.
pub const MIN_BREAKER_COVERAGE_SECONDS: i64 = 60;

/// Basis-point denominator for deviation math (10_000 bps = 100%).
const BPS_DENOMINATOR: u128 = 10_000;

#[program]
pub mod oracle {
    use super::*;

    /// Initializes the oracle state for the pool whose PDA is signing.
    ///
    /// The pool PDA must sign, which on-chain means only the AMM program that
    /// owns the pool can create its oracle (through `invoke_signed`, normally
    /// from the pool's own `initialize_pool`). That binding is what closes the
    /// front-running hole: a third party cannot create — and therefore cannot
    /// configure — the oracle for a pool PDA it does not control, and a pool's
    /// threshold and owner are fixed atomically with the pool itself.
    ///
    /// `owner` is the key allowed to `unpause_pool`. It is an explicit argument
    /// so the pool names its own admin/multisig instead of the rent payer.
    ///
    /// The state is a zero-copy account: a 4 078-byte `OracleState` cannot be
    /// borsh-deserialized onto the 4 KB SBF stack, so every handler touches
    /// the account's bytes in place via `AccountLoader`.
    pub fn initialize(
        ctx: Context<Initialize>,
        max_deviation_bps: u16,
        owner: Pubkey,
    ) -> Result<()> {
        require!(max_deviation_bps > 0, OracleError::InvalidThreshold);
        require_keys_neq!(owner, Pubkey::default(), OracleError::InvalidOwner);

        let pool_key = ctx.accounts.pool.key();
        let oracle_state = &mut ctx.accounts.oracle_state.load_init()?;
        let clock = Clock::get()?;

        oracle_state.pool = pool_key;
        oracle_state.owner = owner;
        oracle_state.is_paused = 0;
        oracle_state.observation_index = 0;
        oracle_state.observation_count = 1;
        oracle_state.bump = ctx.bumps.oracle_state;
        oracle_state.max_deviation_bps = max_deviation_bps;
        // Off by default: a fresh pool has no TWAP, and observations are only
        // written by successful swaps, so failing closed from genesis would
        // block the first swap forever. The pool authority opts in ("armed")
        // once the pool has history.
        oracle_state.strict_breaker = 0;

        // Seed the ring buffer with the first observation. `sqrt_price_x64 = 0`
        // marks it as "price not yet known"; the first observation recorded by
        // the pool starts the accumulator.
        //
        // Only slot 0 is written: the account was just created, so every slot
        // is already zeroed (all-zero bytes *are* `Observation::default()`).
        oracle_state.observations[0] = Observation {
            timestamp: clock.unix_timestamp,
            sqrt_price_x64: 0,
            cumulative_price_x64: 0,
        };

        msg!("Oracle initialized for pool {}", pool_key);
        emit!(OracleInitialized {
            pool: pool_key,
            owner,
            max_deviation_bps,
            timestamp: clock.unix_timestamp,
        });

        Ok(())
    }

    /// Called by the AMM pool after every swap to record the new price.
    pub fn record_observation(ctx: Context<RecordObservation>, sqrt_price_x64: u128) -> Result<()> {
        let oracle_key = ctx.accounts.oracle_state.key();
        let oracle_state = &mut ctx.accounts.oracle_state.load_mut()?;
        let clock = Clock::get()?;

        // Verify caller is the authorized pool.
        require_keys_eq!(
            oracle_state.pool,
            ctx.accounts.authority.key(),
            OracleError::UnauthorizedPool
        );
        // …and that this really is that pool's oracle (S-5).
        require_oracle_pda(oracle_key, &oracle_state.pool)?;
        // The pool must never record a price going back in time: the TWAP
        // accumulator assumes strictly non-decreasing timestamps.
        require!(
            clock.unix_timestamp
                >= oracle_state.observations[oracle_state.observation_index as usize].timestamp,
            OracleError::TimestampMovedBackwards
        );

        write_observation(oracle_state, clock.unix_timestamp, sqrt_price_x64)?;
        emit!(ObservationRecorded {
            pool: oracle_state.pool,
            sqrt_price_x64,
            timestamp: clock.unix_timestamp,
            index: oracle_state.observation_index,
            count: oracle_state.observation_count,
        });

        Ok(())
    }

    /// Calculates the TWAP over a specified time window (in seconds).
    ///
    /// Returns the time-weighted average `sqrt_price_x64` over
    /// `[now - seconds_ago, now]`, or `None` if the window is not covered yet.
    pub fn get_twap(ctx: Context<GetTwap>, seconds_ago: u32) -> Result<Option<u128>> {
        let oracle_key = ctx.accounts.oracle_state.key();
        let oracle_state = ctx.accounts.oracle_state.load()?;
        require_oracle_pda(oracle_key, &oracle_state.pool)?;
        get_twap_impl(&oracle_state, seconds_ago)
    }

    /// The Circuit Breaker guard. Called by the pool before a swap executes.
    ///
    /// Pure check: if the incoming price deviates from the 30-minute TWAP by
    /// more than the stored `max_deviation_bps`, the instruction reverts —
    /// which also reverts the swap it guards. It deliberately does NOT persist
    /// the pause: a reverted instruction's writes are rolled back by the
    /// runtime, so latching is `trip_breaker`'s job, in its own transaction.
    ///
    /// The price is taken from the caller and the caller gates its own swap, so
    /// the instruction is only meaningful coming from the pool that owns this
    /// oracle. That pool must therefore sign: without the signature any program
    /// could probe the TWAP with arbitrary prices, and the check's answer would
    /// be about a price no pool ever had.
    pub fn check_deviation(
        ctx: Context<CheckDeviation>,
        current_sqrt_price_x64: u128,
    ) -> Result<()> {
        let oracle_key = ctx.accounts.oracle_state.key();
        let oracle_state = &*ctx.accounts.oracle_state.load()?;

        // Only the pool this oracle was created for may run the check.
        require_keys_eq!(
            oracle_state.pool,
            ctx.accounts.pool.key(),
            OracleError::UnauthorizedPool
        );
        // …and this must be that pool's oracle (S-5).
        require_oracle_pda(oracle_key, &oracle_state.pool)?;

        // If pool is already paused, block all trades.
        require!(oracle_state.is_paused == 0, OracleError::PoolPaused);

        // Use a 30-minute TWAP window for RWA stability. When the ring buffer
        // cannot reach back that far (a very active pool wraps its 100 slots,
        // or a dormant one has a gap), fall back to the covered window rather
        // than skipping the check entirely - skipping is what made a busy pool
        // unguarded exactly when manipulation is most profitable.
        let twap_price = match breaker_price(oracle_state)? {
            BreakerPrice::Full(twap) => twap,
            BreakerPrice::Partial(twap, coverage) => {
                emit!(BreakerCoveragePartial {
                    pool: oracle_state.pool,
                    coverage_seconds: coverage,
                    required_seconds: DEVIATION_WINDOW_SECONDS,
                });
                msg!(
                    "ALARM: breaker TWAP clipped to {}s of the {}s window",
                    coverage,
                    DEVIATION_WINDOW_SECONDS
                );
                twap
            }
            BreakerPrice::Unavailable => {
                // No usable average at all. Fail closed only when the pool has
                // armed itself; otherwise allow the first trades (there is no
                // history to compare against yet) and make the bypass loud.
                if oracle_state.strict_breaker != 0 {
                    emit!(BreakerBypassRefused {
                        pool: oracle_state.pool,
                        observation_count: oracle_state.observation_count,
                    });
                    msg!("Circuit breaker refusing trade: no usable TWAP (strict mode)");
                    return Err(OracleError::TwapUnavailable.into());
                }
                emit!(BreakerBypassed {
                    pool: oracle_state.pool,
                    observation_count: oracle_state.observation_count,
                    strict: false,
                });
                msg!("ALARM: circuit breaker skipped (no usable TWAP; strict mode off)");
                return Ok(());
            }
        };

        // deviation_bps = |current - twap| / twap * 10_000
        let deviation_bps = diff(current_sqrt_price_x64, twap_price)
            .checked_mul(BPS_DENOMINATOR)
            .ok_or(OracleError::MathOverflow)?
            .checked_div(twap_price)
            .ok_or(OracleError::MathOverflow)?;

        require!(
            deviation_bps <= oracle_state.max_deviation_bps as u128,
            OracleError::PriceDeviationExceeded
        );
        Ok(())
    }

    /// Latches the circuit breaker's pause. Permissionless.
    ///
    /// `check_deviation` reverts when a price is out of line — and a reverted
    /// transaction cannot leave state behind, so the pause would never stick.
    /// This instruction evaluates the same deviation against the same stored
    /// threshold and, when it is exceeded, sets `is_paused` in a transaction
    /// that SUCCEEDS, which is what makes the pause survive. Anyone may call
    /// it (a keeper, an arbitrageur, the pool in a follow-up transaction): it
    /// can only ever pause, never unpause, and only when the math says so.
    pub fn trip_breaker(ctx: Context<TripBreaker>, current_sqrt_price_x64: u128) -> Result<()> {
        let oracle_key = ctx.accounts.oracle_state.key();
        let mut oracle_state = ctx.accounts.oracle_state.load_mut()?;

        // The price this latches a pause on must be the pool's own, so only the
        // pool PDA may supply it. The pool reads it from its state (never from
        // a caller argument) in the instruction that CPIs here, which is what
        // stops an attacker from pausing a healthy pool with a forged price.
        require_keys_eq!(
            oracle_state.pool,
            ctx.accounts.pool.key(),
            OracleError::UnauthorizedPool
        );
        // …and this must be that pool's oracle (S-5).
        require_oracle_pda(oracle_key, &oracle_state.pool)?;
        require!(oracle_state.is_paused == 0, OracleError::PoolPaused);

        let twap_price = match breaker_price(&oracle_state)? {
            BreakerPrice::Full(twap) => twap,
            BreakerPrice::Partial(twap, coverage) => {
                emit!(BreakerCoveragePartial {
                    pool: oracle_state.pool,
                    coverage_seconds: coverage,
                    required_seconds: DEVIATION_WINDOW_SECONDS,
                });
                twap
            }
            BreakerPrice::Unavailable => {
                if oracle_state.strict_breaker != 0 {
                    emit!(BreakerBypassRefused {
                        pool: oracle_state.pool,
                        observation_count: oracle_state.observation_count,
                    });
                    return Err(OracleError::TwapUnavailable.into());
                }
                emit!(BreakerBypassed {
                    pool: oracle_state.pool,
                    observation_count: oracle_state.observation_count,
                    strict: false,
                });
                msg!("ALARM: trip_breaker no-op (no usable TWAP; strict mode off)");
                return Ok(());
            }
        };

        let deviation_bps = diff(current_sqrt_price_x64, twap_price)
            .checked_mul(BPS_DENOMINATOR)
            .ok_or(OracleError::MathOverflow)?
            .checked_div(twap_price)
            .ok_or(OracleError::MathOverflow)?;

        let threshold = oracle_state.max_deviation_bps;
        if deviation_bps > threshold as u128 {
            oracle_state.is_paused = 1;
            emit!(BreakerTripped {
                pool: oracle_state.pool,
                deviation_bps,
                max_deviation_bps: threshold,
                sqrt_price_x64: current_sqrt_price_x64,
            });

            msg!(
                "Circuit breaker tripped: deviation {} bps > {} bps",
                deviation_bps,
                threshold
            );
            return Ok(());
        }
        Err(OracleError::PriceWithinThreshold.into())
    }

    /// Turns the breaker's fail-closed mode on or off.
    ///
    /// With it on, `check_deviation` reverts a swap whenever the oracle cannot
    /// produce a usable average (too little history) instead of silently
    /// allowing the trade. Default is off because observations are only
    /// written by successful swaps: a pool that failed closed from genesis
    /// could never record its first price and would never trade again.
    ///
    /// Only the oracle's `owner` (the pool authority, kept in sync by the AMM's
    /// `accept_authority` CPI) may flip it.
    pub fn set_strict_breaker(ctx: Context<SetStrictBreaker>, strict: bool) -> Result<()> {
        let oracle_key = ctx.accounts.oracle_state.key();
        let oracle_state_read = ctx.accounts.oracle_state.load()?;
        require_oracle_pda(oracle_key, &oracle_state_read.pool)?;
        require_keys_eq!(
            oracle_state_read.owner,
            ctx.accounts.authority.key(),
            OracleError::Unauthorized
        );
        let pool = oracle_state_read.pool;
        drop(oracle_state_read);

        let oracle_state = &mut ctx.accounts.oracle_state.load_mut()?;
        oracle_state.strict_breaker = u8::from(strict);

        emit!(BreakerModeSet {
            pool,
            strict,
            owner: ctx.accounts.authority.key(),
        });
        msg!("Circuit breaker strict mode for pool {}: {}", pool, strict);
        Ok(())
    }

    /// Allows the authority to unpause the pool after a circuit breaker trip.
    pub fn unpause_pool(ctx: Context<UnpausePool>) -> Result<()> {
        // The PDA check needs the recorded pool, which lives in the state, so it
        // runs against a read borrow before the write borrow is taken (S-5).
        let oracle_key = ctx.accounts.oracle_state.key();
        let pool = ctx.accounts.oracle_state.load()?.pool;
        require_oracle_pda(oracle_key, &pool)?;

        let oracle_state = &mut ctx.accounts.oracle_state.load_mut()?;
        require_keys_eq!(
            oracle_state.owner,
            ctx.accounts.authority.key(),
            OracleError::Unauthorized
        );
        oracle_state.is_paused = 0;
        emit!(PoolUnpaused {
            pool,
            owner: oracle_state.owner,
        });

        msg!("Pool unpaused by authority");
        Ok(())
    }

    /// Rotates the key allowed to `unpause_pool`.
    ///
    /// Only the pool PDA may call this, which on-chain means the AMM's own
    /// `accept_authority` CPI. Keeping the owner in sync with the pool authority
    /// closes the stale-owner hole: without it a rotated-out key would retain
    /// the only unpause power and the new authority would have none.
    pub fn set_owner(ctx: Context<SetOwner>, new_owner: Pubkey) -> Result<()> {
        require_keys_neq!(new_owner, Pubkey::default(), OracleError::InvalidOwner);

        let oracle_key = ctx.accounts.oracle_state.key();
        let pool = ctx.accounts.oracle_state.load()?.pool;
        require_oracle_pda(oracle_key, &pool)?;
        require_keys_eq!(pool, ctx.accounts.pool.key(), OracleError::UnauthorizedPool);

        let oracle_state = &mut ctx.accounts.oracle_state.load_mut()?;
        let previous = oracle_state.owner;
        oracle_state.owner = new_owner;
        emit!(OracleOwnerUpdated {
            pool,
            previous,
            current: new_owner,
        });

        msg!("Oracle owner for pool {}: {}", pool, new_owner);
        Ok(())
    }
}

// -----------------------------------------------------------------------
// EVENTS
// -----------------------------------------------------------------------

// Typed events (catalog: `docs/features.md` §5.5), emitted through
// `sol_log_data`. The breaker's two blind spots - a pool that never armed (L-2)
// and a skipped deviation check - are visible as logs in `check_deviation` and
// `trip_breaker`; the events below are the state changes an indexer or keeper
// can follow without polling the ring buffer. See `docs/features.md`.

/// A pool's oracle was created and seeded with a genesis observation.
#[event]
pub struct OracleInitialized {
    pub pool: Pubkey,
    /// Key allowed to `unpause_pool`.
    pub owner: Pubkey,
    pub max_deviation_bps: u16,
    pub timestamp: i64,
}

/// The pool recorded a new price into the ring buffer.
#[event]
pub struct ObservationRecorded {
    pub pool: Pubkey,
    pub sqrt_price_x64: u128,
    pub timestamp: i64,
    /// Ring-buffer slot the observation was written to.
    pub index: u8,
    /// Observations held so far, saturating at the ring size.
    pub count: u8,
}

/// The circuit breaker latched a pause on a pool.
#[event]
pub struct BreakerTripped {
    pub pool: Pubkey,
    /// The deviation that tripped it and the stored threshold, in bps.
    pub deviation_bps: u128,
    pub max_deviation_bps: u16,
    /// The price the pause was latched on.
    pub sqrt_price_x64: u128,
}

/// The breaker skipped a check because no usable TWAP existed (strict mode off).
/// Typed so a keeper can alarm on an unguarded pool instead of scraping logs.
#[event]
pub struct BreakerBypassed {
    pub pool: Pubkey,
    pub observation_count: u8,
    pub strict: bool,
}

/// The breaker refused a trade because no usable TWAP existed (strict mode on).
#[event]
pub struct BreakerBypassRefused {
    pub pool: Pubkey,
    pub observation_count: u8,
}

/// The breaker used a shorter window than configured because the ring buffer
/// did not reach back far enough. The check still ran; the coverage is disclosed.
#[event]
pub struct BreakerCoveragePartial {
    pub pool: Pubkey,
    pub coverage_seconds: i64,
    pub required_seconds: u32,
}

/// The pool owner turned the breaker's fail-closed mode on or off.
#[event]
pub struct BreakerModeSet {
    pub pool: Pubkey,
    pub strict: bool,
    pub owner: Pubkey,
}

/// The owner unpaused a pool after a trip.
#[event]
pub struct PoolUnpaused {
    pub pool: Pubkey,
    pub owner: Pubkey,
}

/// The key allowed to unpause rotated; the pool's `accept_authority` CPIs this.
#[event]
pub struct OracleOwnerUpdated {
    pub pool: Pubkey,
    pub previous: Pubkey,
    pub current: Pubkey,
}

// -----------------------------------------------------------------------
// HELPER FUNCTIONS
// -----------------------------------------------------------------------

/// The account must be the `[b"oracle", pool]` PDA of the pool it records for.
///
/// Written as a handler check rather than an Anchor `seeds` constraint (S-5):
/// the only account a seed could be derived from here is the state's own `pool`
/// field, and an expression that deserialises the account it is checking has to
/// `unwrap` - so a malformed account aborted the program instead of failing a
/// check. The handler is a fine home for it: every one of these instructions
/// already knows the pool (it is either the signer or a recorded field), and
/// checking it here keeps the descriptive `UnauthorizedPool` error as the one a
/// mis-wired caller sees, rather than an anonymous seeds violation.
///
/// `account_key` is passed by value because the caller usually holds a
/// `load_mut` guard on the account at the time.
fn require_oracle_pda(account_key: Pubkey, pool: &Pubkey) -> Result<()> {
    let (expected, _) = Pubkey::find_program_address(&[b"oracle", pool.as_ref()], &crate::ID);
    require_keys_eq!(account_key, expected, OracleError::InvalidOracleState);
    Ok(())
}

/// Advance the ring buffer by one observation, carrying the cumulative price.
///
/// Returns `MathOverflow` when the accumulator cannot represent the next
/// step (L-1): the previous silent fallback dropped the elapsed time from
/// the TWAP with no error and no event, and a quietly-wrong TWAP is worse
/// for a circuit breaker than one that stops. `get_twap_impl` already
/// propagates the same error on its extrapolation path, so the swap that
/// would have consumed the bad average reverts either way — the difference
/// is that now the *state* cannot drift from the caller's assumption, and
/// the error text names the actual failure instead of a deviation that was
/// never measured.
fn write_observation(state: &mut OracleState, now: i64, sqrt_price_x64: u128) -> Result<()> {
    let current_index = state.observation_index as usize;
    let last_observation = state.observations[current_index];

    // The accumulator only advances while a known price was live.
    let new_cumulative =
        if last_observation.sqrt_price_x64 == 0 || last_observation.timestamp == now {
            last_observation.cumulative_price_x64
        } else {
            let elapsed = u128::try_from(now - last_observation.timestamp)
                .map_err(|_| error!(OracleError::MathOverflow))?;
            last_observation
                .cumulative_price_x64
                .checked_add(
                    last_observation
                        .sqrt_price_x64
                        .checked_mul(elapsed)
                        .ok_or(OracleError::MathOverflow)?,
                )
                .ok_or(OracleError::MathOverflow)?
        };

    let new_index = (current_index + 1) % OBSERVATION_COUNT;
    state.observations[new_index] = Observation {
        timestamp: now,
        sqrt_price_x64,
        cumulative_price_x64: new_cumulative,
    };
    state.observation_index = new_index as u8;
    if state.observation_count < OBSERVATION_COUNT as u8 {
        state.observation_count += 1;
    }
    Ok(())
}

/// TWAP core shared by the `get_twap` handler and the circuit breaker.
///
/// `seconds_ago = 0` returns the latest known spot price.
fn get_twap_impl(oracle_state: &OracleState, seconds_ago: u32) -> Result<Option<u128>> {
    let clock = Clock::get()?;
    let now = clock.unix_timestamp;

    if seconds_ago == 0 {
        // A spot request: the newest known price. `None` when no real price
        // has ever been recorded (genesis only). Matches the historical
        // behaviour, which also required at least two observations first.
        if oracle_state.observation_count < 2 {
            return Ok(None);
        }
        let newest = oracle_state.observations[oracle_state.observation_index as usize];
        return Ok(if newest.sqrt_price_x64 == 0 {
            None
        } else {
            Some(newest.sqrt_price_x64)
        });
    }

    let target_timestamp = now.saturating_sub(seconds_ago as i64);
    Ok(twap_at(oracle_state, now, target_timestamp, false)?.map(|(twap, _)| twap))
}

/// Time-weighted average over `[target_timestamp, now]`, and how many seconds
/// of that span the ring buffer could actually cover.
///
/// When the oldest observation is newer than `target_timestamp` the window is
/// either refused (`allow_partial = false`, the public `get_twap` contract) or
/// clipped to that oldest observation (`allow_partial = true`, the breaker's
/// fallback). Clipping is what keeps a busy pool guarded: its 100-slot ring may
/// only reach back minutes instead of the configured 30, and refusing would
/// mean skipping the check entirely.
fn twap_at(
    oracle_state: &OracleState,
    now: i64,
    target_timestamp: i64,
    allow_partial: bool,
) -> Result<Option<(u128, i64)>> {
    let newer_obs = oracle_state.observations[oracle_state.observation_index as usize];
    let count = oracle_state.observation_count as usize;

    // The oldest observation still held: slot 0 until the buffer wraps, then
    // the slot right after the newest one. (Slot 0 is *not* the oldest once
    // the ring has wrapped — it was overwritten in the last cycle.)
    let oldest_idx = if count < OBSERVATION_COUNT {
        0
    } else {
        (oracle_state.observation_index as usize + 1) % OBSERVATION_COUNT
    };
    if count < 2 {
        return Ok(None);
    }

    let target_timestamp = if oracle_state.observations[oldest_idx].timestamp > target_timestamp {
        if !allow_partial {
            return Ok(None);
        }
        oracle_state.observations[oldest_idx].timestamp
    } else {
        target_timestamp
    };

    let window = now.saturating_sub(target_timestamp);
    if window <= 0 {
        return Ok(None);
    }

    // Walk backwards through the ring buffer to bracket the target:
    // `older_obs` is the closest observation at or before it, `upper_obs` the
    // closest one after it. (The oldest-slot check above guarantees the walk
    // finds an `older_obs`; `upper_obs` stays the newest if nothing sits
    // strictly between.)
    let mut older_obs = newer_obs;
    let mut upper_obs = newer_obs;
    for i in 1..count {
        let idx =
            (oracle_state.observation_index as usize + OBSERVATION_COUNT - i) % OBSERVATION_COUNT;
        let candidate = oracle_state.observations[idx];
        older_obs = candidate;
        if candidate.timestamp <= target_timestamp {
            break;
        }
        upper_obs = candidate;
    }

    // TWAP = (cumulative_now - cumulative_target) / (now - target)
    let newer_age = now - newer_obs.timestamp;

    // The newest observation's price has been live since its timestamp, so
    // the accumulator must be extrapolated forward to `now` before dividing.
    let cumulative_now = if newer_obs.sqrt_price_x64 == 0 {
        newer_obs.cumulative_price_x64
    } else {
        newer_obs
            .cumulative_price_x64
            .checked_add(
                newer_obs
                    .sqrt_price_x64
                    .checked_mul(u128::try_from(newer_age).unwrap_or(0))
                    .ok_or(OracleError::MathOverflow)?,
            )
            .ok_or(OracleError::MathOverflow)?
    };

    // The accumulator at the window boundary. Three cases:
    // * the boundary is at or after the newest observation -> the newest price
    //   has been live ever since, so extrapolate the accumulator forward to
    //   the boundary (skipping the stretch where the price was still unknown);
    // * the boundary is exactly an older observation       -> its cumulative;
    // * it falls strictly between two observations         -> interpolate.
    let cumulative_target = if target_timestamp >= newer_obs.timestamp {
        if newer_obs.sqrt_price_x64 == 0 {
            newer_obs.cumulative_price_x64
        } else {
            newer_obs
                .cumulative_price_x64
                .checked_add(
                    newer_obs
                        .sqrt_price_x64
                        .checked_mul(
                            u128::try_from(target_timestamp - newer_obs.timestamp).unwrap_or(0),
                        )
                        .ok_or(OracleError::MathOverflow)?,
                )
                .ok_or(OracleError::MathOverflow)?
        }
    } else if older_obs.timestamp == target_timestamp {
        older_obs.cumulative_price_x64
    } else {
        // Strictly between `older` and `upper`: here `older.timestamp < target
        // < upper.timestamp` by construction, so the span is positive unless
        // two observations share a second (degenerate; treat as at-`older`).
        let time_elapsed = upper_obs.timestamp - older_obs.timestamp;
        let into_window = target_timestamp - older_obs.timestamp;
        let delta = if time_elapsed <= 0 {
            0
        } else {
            upper_obs
                .cumulative_price_x64
                .saturating_sub(older_obs.cumulative_price_x64)
                .checked_mul(u128::try_from(into_window).unwrap_or(0))
                .ok_or(OracleError::MathOverflow)?
                .checked_div(u128::try_from(time_elapsed).unwrap_or(1))
                .unwrap_or(0)
        };
        older_obs
            .cumulative_price_x64
            .checked_add(delta)
            .unwrap_or(older_obs.cumulative_price_x64)
    };

    if cumulative_now <= cumulative_target {
        // A zero-length or all-unknown-price window: nothing to average.
        return Ok(None);
    }

    let twap = cumulative_now
        .saturating_sub(cumulative_target)
        .checked_div(u128::try_from(window).unwrap_or(1))
        .unwrap_or(0);

    if twap == 0 {
        Ok(None)
    } else {
        Ok(Some((twap, window)))
    }
}

/// What the breaker can compare against right now.
enum BreakerPrice {
    /// The full configured window was covered.
    Full(u128),
    /// Only `coverage` seconds were covered (>= `MIN_BREAKER_COVERAGE_SECONDS`).
    Partial(u128, i64),
    /// No usable average at all.
    Unavailable,
}

/// Resolve the breaker's reference price at `now`.
///
/// Pure apart from the state, so the decision is unit-testable without the
/// clock sysvar (which does not exist host-side).
fn breaker_price_at(oracle_state: &OracleState, now: i64) -> Result<BreakerPrice> {
    let target_timestamp = now.saturating_sub(DEVIATION_WINDOW_SECONDS as i64);

    if let Some((twap, _)) = twap_at(oracle_state, now, target_timestamp, false)? {
        return Ok(BreakerPrice::Full(twap));
    }
    if let Some((twap, coverage)) = twap_at(oracle_state, now, target_timestamp, true)? {
        if coverage >= MIN_BREAKER_COVERAGE_SECONDS {
            return Ok(BreakerPrice::Partial(twap, coverage));
        }
    }
    Ok(BreakerPrice::Unavailable)
}

/// `breaker_price_at` against the on-chain clock.
fn breaker_price(oracle_state: &OracleState) -> Result<BreakerPrice> {
    breaker_price_at(oracle_state, Clock::get()?.unix_timestamp)
}

/// |a - b| for u128.
fn diff(a: u128, b: u128) -> u128 {
    a.abs_diff(b)
}

// -----------------------------------------------------------------------
// ACCOUNT STRUCTURES
// -----------------------------------------------------------------------

#[account(zero_copy)]
#[repr(C, packed)]
pub struct OracleState {
    /// The pool PDA authorized to record observations.
    pub pool: Pubkey,
    /// Authority allowed to unpause after a circuit-breaker trip.
    pub owner: Pubkey,
    /// Set when the circuit breaker trips; blocks further deviation checks.
    /// A `u8` rather than `bool` because `bool` is not `Pod` (bytemuck refuses
    /// its invalid bit patterns); borsh-wise it is the same single byte.
    pub is_paused: u8,
    /// Ring-buffer cursor: index of the newest observation.
    pub observation_index: u8,
    /// How many slots of the ring buffer hold real observations (max 100).
    pub observation_count: u8,
    /// Cached PDA bump.
    pub bump: u8,
    /// Deviation threshold (sqrt-price bps) the breaker enforces; fixed at
    /// initialization.
    pub max_deviation_bps: u16,
    /// Historical observations, oldest first in insertion order.
    pub observations: [Observation; OBSERVATION_COUNT],
    /// 1 when `check_deviation` must refuse a trade it cannot verify. Appended
    /// after the observations on purpose: the field offsets every client
    /// decoder already reads do not move, and the account only grows by one
    /// byte (4078 -> 4079).
    pub strict_breaker: u8,
}

impl Default for OracleState {
    // A manual impl (tests only — `[Observation; 100]` has no derived `Default`).
    fn default() -> Self {
        Self {
            pool: Pubkey::default(),
            owner: Pubkey::default(),
            is_paused: 0,
            observation_index: 0,
            observation_count: 0,
            bump: 0,
            max_deviation_bps: 0,
            observations: [Observation::default(); OBSERVATION_COUNT],
            strict_breaker: 0,
        }
    }
}

impl OracleState {
    // 8 (discriminator) + pod size of the packed struct:
    // 32 (pool) + 32 (owner) + 1 (is_paused) + 1 (observation_index)
    // + 1 (observation_count) + 1 (bump) + 2 (max_deviation_bps)
    // + 100 * 40 (Observation) + 1 (strict_breaker, appended) = 4 079.
    // Packed repr keeps the pod layout identical to the borsh layout and the
    // alignment at 1, which `AccountLoader`'s in-place byte mapping requires
    // (account data starts 8 bytes in — never 16-aligned).
    pub const LEN: usize = 8 + 32 + 32 + 1 + 1 + 1 + 1 + 2 + (40 * OBSERVATION_COUNT) + 1;
}

/// A single price observation. Zero-copy + packed: it lives inside the
/// pod-interpreted `OracleState`, where the memory layout must equal the
/// borsh layout (40 bytes, no padding).
#[zero_copy]
#[repr(C, packed)]
#[derive(Default)]
pub struct Observation {
    pub timestamp: i64,
    pub sqrt_price_x64: u128,
    pub cumulative_price_x64: u128,
}

// -----------------------------------------------------------------------
// INSTRUCTION ACCOUNTS
// -----------------------------------------------------------------------

#[derive(Accounts)]
pub struct Initialize<'info> {
    #[account(
        init,
        payer = payer,
        space = OracleState::LEN,
        seeds = [b"oracle", pool.key().as_ref()],
        bump
    )]
    pub oracle_state: AccountLoader<'info, OracleState>,

    /// The pool PDA this oracle records for. Must sign: only the AMM program
    /// that owns the pool can produce this signature, so a third party cannot
    /// create (and configure) the oracle under someone else's pool.
    pub pool: Signer<'info>,

    /// Pays for the oracle state. Separate from `pool`, which is a program
    /// account and cannot be a fee payer.
    #[account(mut)]
    pub payer: Signer<'info>,

    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct RecordObservation<'info> {
    /// The address is pinned in the handler, not by `seeds` (S-5): the only
    /// seed available is the state's own `pool` field, and reading it there has
    /// to `unwrap`, which turns a malformed account into a program abort. The
    /// handler requires `oracle_state.pool == authority.key()` and then that the
    /// account is that pool's own oracle - the same two checks, both fallible.
    #[account(mut)]
    pub oracle_state: AccountLoader<'info, OracleState>,

    /// The pool PDA calling the oracle. Must be a signer.
    /// CHECK: a signer, and matched against `oracle_state.pool` in the handler.
    #[account(signer)]
    pub authority: UncheckedAccount<'info>,
}

#[derive(Accounts)]
pub struct GetTwap<'info> {
    /// The PDA is checked in the handler (`require_oracle_pda`) against the pool
    /// the state records, which keeps S-5's `unwrap` out of the constraint.
    pub oracle_state: AccountLoader<'info, OracleState>,
}

#[derive(Accounts)]
pub struct CheckDeviation<'info> {
    /// Pinned in the handler, not by `seeds` (S-5): see `require_oracle_pda`.
    /// The handler requires `oracle_state.pool == pool.key()` first, so a
    /// signer that is not the pool reports `UnauthorizedPool`.
    pub oracle_state: AccountLoader<'info, OracleState>,

    /// The pool PDA this oracle belongs to. Must sign — see
    /// `check_deviation`. The pool reads its own price from state and passes
    /// it, so the checked price is authenticated even though the pool's swap
    /// instruction stays permissionless.
    pub pool: Signer<'info>,
}

#[derive(Accounts)]
pub struct TripBreaker<'info> {
    /// Pinned in the handler, not by `seeds` (S-5): see `require_oracle_pda`.
    /// The handler requires `oracle_state.pool == pool.key()` first, so a
    /// signer that is not the pool reports `UnauthorizedPool`.
    #[account(mut)]
    pub oracle_state: AccountLoader<'info, OracleState>,

    /// The pool PDA. Must sign — see `initialize`. The pool instruction that
    /// reaches this CPI reads the pool's price from state and passes it along,
    /// so the price is authenticated even though this instruction is
    /// permissionless to trigger through the pool.
    pub pool: Signer<'info>,
}

#[derive(Accounts)]
pub struct SetStrictBreaker<'info> {
    #[account(mut)]
    pub oracle_state: AccountLoader<'info, OracleState>,

    /// The oracle's `owner` (the pool authority). Not the pool PDA: this is a
    /// risk-policy switch, not a price write, so it is signed by the same
    /// admin key that can unpause and that the AMM's `accept_authority` rotates.
    pub authority: Signer<'info>,
}

#[derive(Accounts)]
pub struct UnpausePool<'info> {
    /// The context carries no pool account to derive the address from, so the
    /// PDA is checked in the handler against the pool the state records (S-5).
    #[account(mut)]
    pub oracle_state: AccountLoader<'info, OracleState>,

    pub authority: Signer<'info>,
}

#[derive(Accounts)]
pub struct SetOwner<'info> {
    #[account(mut)]
    pub oracle_state: AccountLoader<'info, OracleState>,

    /// The pool PDA this oracle records for. Must sign, so only the AMM that
    /// owns the pool can rotate the unpause owner.
    pub pool: Signer<'info>,
}

// -----------------------------------------------------------------------
// ERRORS
// -----------------------------------------------------------------------

#[error_code]
pub enum OracleError {
    #[msg("Unauthorized pool attempting to write to oracle")]
    UnauthorizedPool,
    #[msg("Unauthorized to unpause pool")]
    Unauthorized,
    #[msg("Pool is currently paused due to price deviation")]
    PoolPaused,
    #[msg("Price deviation exceeded maximum allowed threshold")]
    PriceDeviationExceeded,
    #[msg("Not enough observations to calculate TWAP")]
    NotEnoughObservations,
    #[msg("Observation for target timestamp not found")]
    ObservationNotFound,
    #[msg("Timestamp moved backwards")]
    TimestampMovedBackwards,
    #[msg("Math overflow")]
    MathOverflow,
    #[msg("Deviation threshold must be greater than zero")]
    InvalidThreshold,
    #[msg("Price is within the deviation threshold; breaker did not trip")]
    PriceWithinThreshold,
    #[msg("The oracle owner cannot be the default pubkey")]
    InvalidOwner,
    #[msg("The account is not the oracle PDA for the pool it records")]
    InvalidOracleState,
    #[msg("No usable TWAP: the breaker is in strict mode and cannot verify this price")]
    TwapUnavailable,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fill a state with one observation per second at a constant price.
    fn constant_price_state(price: u128, now: i64) -> OracleState {
        let mut state = OracleState {
            observation_count: 1,
            observation_index: 0,
            observations: [Observation::default(); OBSERVATION_COUNT],
            ..Default::default()
        };
        state.observations[0] = Observation {
            timestamp: now - 120,
            sqrt_price_x64: price,
            cumulative_price_x64: 0,
        };
        for t in (now - 119)..=now {
            write_observation(&mut state, t, price).unwrap();
        }
        state
    }

    #[test]
    fn ring_buffer_wraps_and_counts() {
        let mut state = OracleState {
            observation_count: 1,
            ..Default::default()
        };
        for t in 0..(OBSERVATION_COUNT as i64 + 10) {
            write_observation(&mut state, t, 1_000).unwrap();
        }
        assert_eq!(state.observation_count as usize, OBSERVATION_COUNT);
        // 110 writes after genesis: the cursor sits at 110 % 100.
        assert_eq!(state.observation_index as usize, 10);
        // The genesis slot was overwritten; slot 11 holds t = 10.
        // (Fields of packed structs are read by value; taking a reference,
        // as `assert_eq!` would, is a compile error.)
        let rewritten = state.observations[(10 + 1) % OBSERVATION_COUNT];
        let rewritten_ts = rewritten.timestamp;
        assert_eq!(rewritten_ts, 10);
    }

    #[test]
    fn constant_price_gives_constant_twap() {
        let now = 10_000_i64;
        let state = constant_price_state(2_000, now);
        // get_twap_impl reads Clock::get(); emulate by checking the accumulator
        // math directly: cumulative over the last 60s equals 60 * price.
        let newest = state.observations[state.observation_index as usize];
        let oldest = state.observations[0];
        let elapsed = newest.timestamp - oldest.timestamp;
        // TWAP between two snapshots = Δcumulative / Δtime = the constant price.
        let avg = (newest.cumulative_price_x64 - oldest.cumulative_price_x64) / elapsed as u128;
        assert_eq!(avg, 2_000);
    }

    #[test]
    fn changing_price_averages_correctly() {
        let mut state = OracleState {
            observation_count: 1,
            observations: [Observation::default(); OBSERVATION_COUNT],
            ..Default::default()
        };
        // 100 seconds at price 1_000, then 100 seconds at price 3_000.
        state.observations[0] = Observation {
            timestamp: 0,
            sqrt_price_x64: 1_000,
            cumulative_price_x64: 0,
        };
        for t in 1..=100 {
            write_observation(&mut state, t, 1_000).unwrap();
        }
        for t in 101..=200 {
            write_observation(&mut state, t, 3_000).unwrap();
        }
        // After 200 writes the cursor wrapped to slot 0: newest is t = 200,
        // and slot 1 holds t = 101. The window [101, 200] is all-3000.
        let newest = state.observations[state.observation_index as usize];
        let older = state.observations[1];
        let (newest_ts, newest_cum) = (newest.timestamp, newest.cumulative_price_x64);
        let (older_ts, older_cum) = (older.timestamp, older.cumulative_price_x64);
        assert_eq!(newest_ts, 200);
        let avg = (newest_cum - older_cum) / (newest_ts - older_ts) as u128;
        assert_eq!(avg, 3_000);
        // Full-history average carries the extra tick the old price stayed
        // live (the accumulator is genesis-based): 398_000 / 200 = 1990.
        assert_eq!(newest_cum / newest_ts as u128, 1_990);
    }

    #[test]
    fn deviation_math_is_symmetric() {
        assert_eq!(diff(120, 100), 20);
        assert_eq!(diff(100, 120), 20);
        // 20 over 100 in bps is 2000.
        assert_eq!(diff(120, 100) * 10_000 / 100, 2_000);
    }

    /// A constant-price series from `first_ts` to `last_ts` inclusive, sampled
    /// every `step` seconds (the genesis slot is `first_ts`).
    fn seeded(price: u128, first_ts: i64, last_ts: i64, step: i64) -> OracleState {
        let mut state = OracleState {
            observation_count: 1,
            observation_index: 0,
            observations: [Observation::default(); OBSERVATION_COUNT],
            ..Default::default()
        };
        state.observations[0] = Observation {
            timestamp: first_ts,
            sqrt_price_x64: price,
            cumulative_price_x64: 0,
        };
        let mut t = first_ts + step;
        while t <= last_ts {
            write_observation(&mut state, t, price).unwrap();
            t += step;
        }
        state
    }

    #[test]
    fn breaker_uses_the_full_window_when_covered() {
        let now = 10_000_i64;
        let state = seeded(2_000, now - DEVIATION_WINDOW_SECONDS as i64, now, 20);
        match breaker_price_at(&state, now).unwrap() {
            BreakerPrice::Full(price) => assert_eq!(price, 2_000),
            _ => panic!("expected a full-window TWAP"),
        }
    }

    #[test]
    fn breaker_clips_to_the_covered_window_instead_of_skipping() {
        // 600s of history for a 1800s window: a busy (or newly revived) pool.
        let now = 10_000_i64;
        let state = seeded(2_000, now - 600, now, 20);
        match breaker_price_at(&state, now).unwrap() {
            BreakerPrice::Partial(price, coverage) => {
                assert_eq!(price, 2_000);
                assert_eq!(coverage, 600);
            }
            _ => panic!("expected a clipped-window TWAP, not a skip"),
        }
    }

    #[test]
    fn a_too_short_history_is_unavailable_not_a_one_second_average() {
        let now = 10_000_i64;
        // 30s of coverage is below MIN_BREAKER_COVERAGE_SECONDS.
        let state = seeded(2_000, now - 30, now, 10);
        assert!(matches!(
            breaker_price_at(&state, now).unwrap(),
            BreakerPrice::Unavailable
        ));
    }

    #[test]
    fn a_genesis_only_oracle_is_unavailable() {
        let now = 10_000_i64;
        let mut state = OracleState {
            observation_count: 1,
            ..Default::default()
        };
        state.observations[0] = Observation {
            timestamp: now - 5,
            sqrt_price_x64: 0,
            cumulative_price_x64: 0,
        };
        assert!(matches!(
            breaker_price_at(&state, now).unwrap(),
            BreakerPrice::Unavailable
        ));
    }

    #[test]
    fn the_public_get_twap_still_refuses_an_uncovered_window() {
        // Clipping is breaker-only; the public window contract is unchanged.
        let now = 10_000_i64;
        let state = seeded(2_000, now - 600, now, 20);
        let target = now - 1_800;
        assert!(twap_at(&state, now, target, false).unwrap().is_none());
        assert!(twap_at(&state, now, target, true).unwrap().is_some());
    }

    #[test]
    fn strict_mode_defaults_off_for_a_new_state() {
        assert_eq!(OracleState::default().strict_breaker, 0);
        // Layout: the appended flag is the last byte, so no earlier offset moves.
        assert_eq!(OracleState::LEN, 8 + 70 + 40 * OBSERVATION_COUNT + 1);
    }
}
