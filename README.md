# RWA DEX on Solana

A Solana-based decentralized exchange for real-world assets (RWA), built around
institutional-grade execution, compliance-aware settlement, and a Vite-based
trading console.

The protocol pairs **Token-2022 RWA mints** (transfer hook + metadata + transfer
fee + permanent delegate) with **KYC-gated pools**, **TWAP circuit breakers**,
and a **T+N settlement clearinghouse**, then ships four AMM engines that all
route through the same rails.

## Status

| Layer | State |
| --- | --- |
| Anchor programs | 11 programs + 2 shared libs, SBPF v1 build clean |
| Frontend | Vite + React + TypeScript trading console (`app/web`) |
| Unit tests | `cargo test --workspace` — 244 tests, green |
| End-to-end tests | `tests/e2e` (LiteSVM, built SBF images) — 113 cases, green |
| Observability | Typed Anchor events on every state transition in all 11 programs (catalog: [`docs/features.md` §5.5](docs/features.md#55-typed-events)) |
| Security review | [`docs/security-review.md`](docs/security-review.md) — findings fixed, accepted, or recorded as open design gaps; Round 7's A-1 (hook/metadata authorities) and A-2 (release-time KYC) are fixed |

## Repository layout

```text
solana-rwa-dex/
├── Anchor.toml                 # program ids, local validator, test config
├── Cargo.toml                  # workspace: programs/* + libs/*
├── rust-toolchain.toml
├── programs/                   # eleven deployable Anchor programs
│   ├── rwa_mint/
│   ├── transfer_hook/
│   ├── kyc_gate/
│   ├── order_book/
│   ├── oracle/
│   ├── settlement/
│   ├── hooks/
│   ├── dlmm/
│   ├── maverick/
│   ├── clmm/
│   └── twamm/
├── libs/                       # shared crates compiled into the programs
│   ├── math_core/              # Q64.64 fixed-point math, u256, tick/sqrt-price
│   └── program_governance/     # shared `require_upgrade_authority` + PDA helper
├── app/
│   ├── web/                    # Vite + React trading console (see web/README.md)
│   └── web-README.md           # legacy pointer → web/README.md
├── tests/                      # see tests/README.md for the three layers
│   ├── e2e/                    # LiteSVM end-to-end suite (its own workspace)
│   └── ts/                     # TypeScript integration suite (live validator)
├── docs/
│   ├── README.md               # documentation hub and index
│   ├── features.md             # full-stack feature catalog
│   ├── proposed-features.md    # open proposals and feasibility analysis
│   ├── security-review.md      # findings, fixes and accepted risks
│   ├── architecture.md
│   ├── algorithms.md           # one diagram + worked example per algorithm
│   ├── risk.md
│   └── trading-strategies.md
├── scripts/                    # deploy + validator helpers (see scripts/README.md)
├── packages/shared/            # planned framework-free client package
├── services/                   # planned indexer / oracle / analytics specs
└── infra/                      # planned environments, topology, ops
```

## On-chain programs

| Program | Role |
| --- | --- |
| `rwa_mint` | Creates and manages Token-2022 RWA mints (transfer hook, metadata pointer, transfer fee, permanent delegate). Permissionless factory; the mint authority is the on-chain issuer, while the hook and metadata authorities are the per-mint `[b"rwa-authority"]` PDA (hook changes are timelocked and upgrade-authority gated; metadata is immutable). |
| `transfer_hook` | RFC-6962 Merkle whitelist enforced on every transfer, checking **both** source and destination proofs. The proofs are held in per-institution `WhitelistEntry` PDAs, since Token-2022 builds the hook's instruction data itself and forwards nothing from the transfer. |
| `kyc_gate` | Issues soulbound (non-transferable) KYC attestations, in cohort batches (`issue_kyc_batch` / `revoke_kyc_batch`), and exposes `verify_kyc`, which pools CPI into before a swap. |
| `oracle` | Time-weighted average price from pool-recorded observations, plus a circuit breaker that blocks deviating trades. |
| `settlement` | T+N escrow for swap output: release requires the settlement slot, an active expiry window, and a valid secp256k1 Transfer Agent signature over `keccak256(trade_id ‖ taker ‖ mint ‖ amount)`. Includes hard deadline (`refund_expired`), optional per-mint agent keys, and authority-signed batch exits (`cancel_settlement_batch`). |
| `order_book` | Resting limit orders with partial fills. Makers escrow base (ask) or quote (bid) into an order-owned ATA; takers fill any amount at the maker's price. Proceeds route through the hooks → settlement T+N rail when wired, and every order's funds are isolated in its own escrow. |
| `hooks` | Post-swap hook (`after_swap`) that routes AMM output into the settlement escrow instead of paying the taker directly. |
| `dlmm` | Bin-based dynamic liquidity market maker. |
| `maverick` | Dynamic distribution AMM with permissionless bin moves that follow the price. |
| `clmm` | Uniswap-v3-style concentrated liquidity, continuous Q64.64 curve, exact fee accounting, Token-2022 transfer fee gross-up, admin pause. |
| `twamm` | Time-weighted average market maker for institutional block orders; opposing orders net before the embedded AMM is touched. |

Shared libraries:

- **`math_core`** — Q64.64 fixed-point arithmetic, 256-bit multiply/divide, tick
  and sqrt-price math, and swap-step computation.
- **`program_governance`** — `require_upgrade_authority`, used by one-time
  initializers to gate on the program's own upgrade authority (read from the
  loader's `ProgramData` account), and `ensure_pda_account`, the PDA-safe
  replacement for a hand-rolled `create_account` when the account's size
  depends on state.

## Frontend

`app/web` is a Vite + React + TypeScript console that encodes Anchor
instructions directly (no generated IDL client). It has one page per protocol —
Dashboard, Portfolio, Orders, CLMM, DLMM, Maverick, TWAMM, Settlement, RWA
Assets, KYC & Whitelist — plus Enterprise (roles, multisig proposal queue,
address book) and
Audit (transaction history + NAV metadata) — with wallet/cluster context and
PDAs/decoders mirrored from the on-chain seeds. A sample-data mode (`?sample=1`)
renders the whole console from fixtures without a cluster and blocks sending.

```bash
cd app/web
bun install
bun run dev        # dev server
bun run build      # type-check + production build
bun run lint
```

See [`app/web/README.md`](app/web/README.md) for the client architecture.

### Git hooks

`bun install` in `app/web` installs the repository's git hooks via the `prepare`
script. [`lefthook.yml`](lefthook.yml) runs commitlint on every commit message, so
messages must follow [Conventional Commits](https://www.conventionalcommits.org/)
— `feat(web): …`, `fix(settlement): …`, `chore: …`.

The install runs `lefthook install` followed by `bun run fix:hooks`
(`app/web/scripts/fix-git-hooks.ts`), which rewrites the generated hooks to quote
the binary path. lefthook's stock hook leaves that path unquoted, and this
checkout's path contains a space, so the unpatched hook fails to find its binary
and skips commitlint while still exiting 0. If you ever run `lefthook install`
by hand, re-run `bun run fix:hooks` afterwards.

The `pre-commit` stage scans the staged diff for secrets with
[gitleaks](https://github.com/gitleaks/gitleaks) (`scripts/gitleaks-staged.sh`).
gitleaks is not vendored: run `bash scripts/install-gitleaks.sh` once to drop a
pinned, checksum-verified release into `.tools/` (gitignored). Without it the
hook prints a warning and lets the commit through, so a fresh clone can commit
before installing anything.

A commit can bypass both checks with `LEFTHOOK=0 git commit …` (or
`git commit --no-verify`). CI (`.github/workflows/ci.yml`) checks Rust
formatting and clippy (`-D warnings`) and runs the unit suite, builds the SBF
images and runs the LiteSVM e2e suite, then runs the web tests, type-check and
lint. Commit messages and staged secrets are still enforced only by the local
hooks, so a bypassed commit is not re-checked in CI.

## Getting started

Prerequisites: Rust, the Anchor CLI, the Solana CLI (3.1.10), and Bun for the
frontend.

```bash
./scripts/build-programs.sh               # IDLs + all programs to target/deploy/*.so
cargo test --workspace                    # unit tests
(cd tests/e2e && cargo test)              # end-to-end tests against the built images
```

The e2e suite is a **separate Cargo workspace** under `tests/e2e`: it executes
the compiled `.so` images inside LiteSVM and depends on the Solana stack that VM
is built from. Run `./scripts/build-programs.sh` before it so the images are
current — a bare `anchor build` is not enough: it aborts on a keypair/
`declare_id!` mismatch and emits SBPF v0 images the pinned toolchain cannot load
(see `scripts/README.md`).

`target/` is ignored and not tracked: every build writes there, so a fresh
checkout runs the build script before the e2e suite and keeps its artifacts out
of `git status`.

## Program ids

Ids are cluster-independent: they are baked into each crate's `declare_id!` and
into the keypairs under `target/deploy`, so a client's PDAs do not change with
the cluster. The keypairs themselves are not tracked, so a fresh clone has none:
`deploy-localnet.sh` loads the images at their ids in the validator's genesis
block and needs no keypair, while `deploy-devnet.sh` verifies the keypair it has
against the id before deploying.

| Program | ID |
| --- | --- |
| `clmm` | `GKvqhzy7V6MN8YRuQchWahMJLG4cbHWdWzEWyoSG1XNU` |
| `dlmm` | `5JPnmJouZ3yE9Xwaacjtr5F2E1ShYGxJ1mR4UV9EFE3c` |
| `hooks` | `B5thQMyLNmPsgWVnsscaP4BFUMVW7QFwnufiJKq6Y1DA` |
| `kyc_gate` | `7Tqk6HWJcnEPAdNdRy4ZfqreaNuT9nqFSCLdnLCYnDK1` |
| `maverick` | `9hQXDPwodmaTZYaAEDVE8EWRKb3d39Wr2Lb3zFgSaBW4` |
| `oracle` | `4ENC2RRJGUhttqMvqztBBFtP7dn3cvMQZvgfBG1pmFoj` |
| `order_book` | `3ACX2Lc67uZW65PA3QbYRLttmxE766eSDyD9Sd2yggwD` |
| `rwa_mint` | `5GbeJh4sySASsdH2zRdFX85LuXnu5y3rBkqhVi76Lzho` |
| `settlement` | `58sKC5UqKZrMrSj5bGoEdyfwbckm2CwvrHPDCbESoLJ6` |
| `transfer_hook` | `fo9ANuG3MfLiiQcqipXLNaSoPoMyp4ArAzJtwNbhxNS` |
| `twamm` | `FeApqgNan2ifjbhzK1dvDJxdEM45xEEgFJPpCzKr72H9` |

Deploy helpers live in `scripts/` (`deploy-localnet.sh`, `deploy-devnet.sh`,
`start-local-validator.sh`).

## Vision and roadmap

The target is an institutional RWA venue, not just a swap app: tokenized
real-estate, private credit, commodities, carbon, treasuries, and structured
products traded with compliance-aware execution and auditable settlement.

Implemented today: Token-2022 asset issuance with a transfer-hook whitelist,
soulbound KYC gating, a TWAP circuit breaker, T+N escrow settlement, a
partial-fill limit order book, four AMM engines that plug into those rails, and
typed events for every state transition so an indexer can follow fills, KYC,
whitelist and settlement without diffing account state.

Still ahead:

- Off-chain order management services (order history, fills index, desk APIs)
- Smart routing across pools and venues
- Off-chain indexing and analytics (the `services/` placeholders are unfilled,
  but no longer blocked on missing on-chain events)
- Portfolio strategy automation and rebalancing
- Production monitoring and dashboards, and multi-asset risk limits

See the [Documentation Hub](docs/README.md), [`docs/architecture.md`](docs/architecture.md),
[`docs/risk.md`](docs/risk.md), [`docs/trading-strategies.md`](docs/trading-strategies.md), and
[`docs/security-review.md`](docs/security-review.md) for full architectural,
risk, trading, and security specifications.
