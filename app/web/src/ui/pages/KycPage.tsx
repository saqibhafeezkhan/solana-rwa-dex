import { useState, useMemo } from 'react'
import { PublicKey } from '@solana/web3.js'
import { useApp } from '../useApp'
import {
  ActionButton,
  Badge,
  EmptyHint,
  Field,
  FormRow,
  KeyValue,
  Panel,
  TextInput,
} from '../components'
import { useAccountState } from '../useAccountState'
import { MerkleProofBuilder, MerkleTreeVisualizer } from '../components/MerkleProofBuilder'
import {
  TOKEN_2022_PROGRAM_ID,
  ata,
  hookAuthority,
  kycConfig,
  transferHookConfig,
  transferHookWhitelistEntry,
} from '@rwa-dex/sdk'
import { loadKycConfig, loadTokenAccount } from '@rwa-dex/sdk'
import {
  ensureAtaInstruction,
  hooksFundHookAuthority,
  kycAcceptAuthority,
  kycCancelAuthorityProposal,
  kycInitializeMint,
  kycIssue,
  kycIssueBatch,
  kycProposeAuthority,
  kycRevoke,
  kycRevokeBatch,
  kycVerify,
  transferHookCloseWhitelistEntriesBatch,
  transferHookCloseWhitelistEntry,
  transferHookAcceptAuthority,
  transferHookCancelAuthorityProposal,
  transferHookInitialize,
  transferHookProposeAuthority,
  transferHookSetPaused,
  transferHookSetWhitelistEntriesBatch,
  transferHookSetWhitelistEntry,
  transferHookUpdateRoot,
} from '@rwa-dex/sdk'

function hexToBytes(hex: string): Uint8Array {
  const clean = hex.replace(/^0x/, '').replace(/[^0-9a-fA-F]/g, '')
  if (clean.length % 2 !== 0) throw new Error('hex length must be even')
  const out = new Uint8Array(clean.length / 2)
  for (let i = 0; i < out.length; i++) out[i] = parseInt(clean.slice(i * 2, i * 2 + 2), 16)
  return out
}

interface WhitelistBatchEntry {
  owner: PublicKey
  proof: Uint8Array[]
}

/**
 * One entry per line: `wallet` or `wallet, proofNode, proofNode…`.
 * All-or-nothing, so one malformed wallet cannot silently narrow the batch.
 */
function parseWhitelistBatchEntries(text: string): WhitelistBatchEntry[] | null {
  const lines = text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)
  if (lines.length === 0 || lines.length > 8) return null

  const entries: WhitelistBatchEntry[] = []
  const seen = new Set<string>()
  for (const line of lines) {
    const parts = line.split(/[,\s]+/).filter(Boolean)
    if (parts.length === 0) return null
    let owner: PublicKey
    try {
      owner = new PublicKey(parts[0])
    } catch {
      return null
    }
    if (seen.has(owner.toBase58())) return null
    seen.add(owner.toBase58())

    const proof: Uint8Array[] = []
    for (const node of parts.slice(1)) {
      const clean = node.replace(/^0x/, '').replace(/[^0-9a-fA-F]/g, '')
      if (clean.length !== 64) return null
      proof.push(hexToBytes(clean))
    }
    entries.push({ owner, proof })
  }
  return entries
}

function parseWalletList(text: string, max: number): PublicKey[] | null {
  const values = text.split(/[,\s]+/).filter(Boolean)
  if (values.length === 0 || values.length > max) return null
  const keys: PublicKey[] = []
  for (const value of values) {
    try {
      keys.push(new PublicKey(value))
    } catch {
      return null
    }
  }
  return keys
}

export function KycPage() {
  const { connection, publicKey, send } = useApp()

  const config = useAccountState(() => loadKycConfig(connection, kycConfig()), [connection])

  // ---- KYC attestations ----
  const [institution, setInstitution] = useState('')
  const [batchInstitutions, setBatchInstitutions] = useState('')
  const [newAuthority, setNewAuthority] = useState('')

  // ---- Transfer hook whitelist ----
  // The whitelist config is per mint, so every hook action below needs the mint
  // being administered; an unparseable entry leaves the buttons disabled.
  const [hookMint, setHookMint] = useState('')
  const hookMintKey = (() => {
    if (!hookMint) return null
    try {
      return new PublicKey(hookMint)
    } catch {
      return null
    }
  })()
  const [rootHex, setRootHex] = useState('')
  const [whitelistInput, setWhitelistInput] = useState('')
  const [sourceWallet, setSourceWallet] = useState('')
  const [destWallet, setDestWallet] = useState('')
  const [entryWallet, setEntryWallet] = useState('')
  const [entryProofHex, setEntryProofHex] = useState('')

  // Batch whitelist maintenance: one entry per line, then a batch delist list.
  const [batchEntriesText, setBatchEntriesText] = useState('')
  const [batchDelistText, setBatchDelistText] = useState('')

  // ---- Hooks escrow router ----
  const [fundLamports, setFundLamports] = useState('100000000')

  const myAttestation = useAccountState(
    async () => {
      if (!publicKey || !config.state) return null
      const address = ata(publicKey, config.state.kycMint, TOKEN_2022_PROGRAM_ID)
      try {
        return (await loadTokenAccount(connection, address)).amount
      } catch {
        return 0n
      }
    },
    [connection, publicKey, config.state?.kycMint.toBase58()],
  )

  // Parse the whitelist from a comma/space-separated list of Base58 pubkeys.
  const whitelist = useMemo(() => {
    if (!whitelistInput.trim()) return []
    return whitelistInput
      .split(/[,\s]+/)
      .map((s) => s.trim())
      .filter((s) => s.length > 0)
      .map((s) => {
        try {
          return new PublicKey(s)
        } catch {
          return null
        }
      })
      .filter((pk): pk is PublicKey => pk !== null)
  }, [whitelistInput])

  const sourceKey = useMemo(() => {
    if (sourceWallet) {
      try {
        return new PublicKey(sourceWallet)
      } catch {
        return null
      }
    }
    return publicKey ?? null
  }, [sourceWallet, publicKey])

  const destKey = useMemo(() => {
    if (!destWallet) return null
    try {
      return new PublicKey(destWallet)
    } catch {
      return null
    }
  }, [destWallet])

  // The whitelist entry the hook actually reads. Its proof is the same Merkle
  // path the builder below derives; the program refuses one that does not fold to
  // the published root, so pasting a stale path fails here rather than at the
  // next transfer.
  const entryOwner = useMemo(() => {
    if (!entryWallet) return null
    try {
      return new PublicKey(entryWallet)
    } catch {
      return null
    }
  }, [entryWallet])

  const entryProof = useMemo(() => {
    if (!entryProofHex.trim()) return [] // a single-member tree needs none
    try {
      return entryProofHex
        .split(/[,\s]+/)
        .filter((element) => element.length > 0)
        .map(hexToBytes)
    } catch {
      return null
    }
  }, [entryProofHex])

  const batchEntries = useMemo(() => parseWhitelistBatchEntries(batchEntriesText), [batchEntriesText])
  const batchDelist = useMemo(() => parseWalletList(batchDelistText, 8), [batchDelistText])

  const institutionAta = (() => {
    try {
      return institution && config.state ? ata(new PublicKey(institution), config.state.kycMint, TOKEN_2022_PROGRAM_ID) : null
    } catch {
      return null
    }
  })()

  // All-or-nothing parse: a typo in one entry must reject the batch, not
  // silently narrow it to the entries that happened to parse.
  const batchWallets = useMemo(() => {
    const values = batchInstitutions.split(/[,\s]+/).filter(Boolean)
    if (values.length === 0 || values.length > 20) return null
    const keys: PublicKey[] = []
    for (const value of values) {
      try {
        keys.push(new PublicKey(value))
      } catch {
        return null
      }
    }
    return keys
  }, [batchInstitutions])

  return (
    <>
      <div className="grid-2">
        {/* The gate and the escrow router share one column, so the router fills
            the space the gate alone used to leave empty. */}
        <div className="panel-stack">
          <Panel
            title="KYC gate"
            aside={config.state ? <Badge tone="good">deployed</Badge> : <Badge tone="bad">not deployed</Badge>}
            subtitle="Soulbound attestations. Pools wired with the KYC rail require one from every trader."
          >
            {config.state ? (
              <KeyValue
                rows={[
                  ['Authority', config.state.authority.toBase58()],
                  ['Attestation mint', config.state.kycMint.toBase58()],
                  [
                    'My attestation',
                    myAttestation.state !== null ? (
                      myAttestation.state > 0n ? (
                        <Badge key="approved" tone="good">approved</Badge>
                      ) : (
                        <Badge key="none" tone="warn">none</Badge>
                      )
                    ) : (
                      '—'
                    ),
                  ],
                ]}
              />
            ) : (
              <EmptyHint>{config.error ?? 'Run initialize once as the program deployer.'}</EmptyHint>
            )}
            <div className="form">
              <FormRow>
                <Field label="Institution wallet">
                  <TextInput value={institution} onChange={(e) => setInstitution(e.target.value)} placeholder="Base58 pubkey" />
                </Field>
                <ActionButton
                  label="Issue KYC"
                  onClick={() => {
                    if (!publicKey || !config.state) return
                    const wallet = new PublicKey(institution)
                    // The gate expects the attestation account to exist; it takes
                    // no ATA-program account and cannot create one itself.
                    void send('KYC issue', [
                      ensureAtaInstruction(connection, wallet, config.state.kycMint, publicKey, TOKEN_2022_PROGRAM_ID),
                      kycIssue(publicKey, wallet),
                    ])
                  }}
                  disabled={!publicKey || !institution || !config.state}
                />
                <ActionButton
                  label="Revoke KYC"
                  variant="danger"
                  onClick={() => void send('KYC revoke', [kycRevoke(publicKey!, new PublicKey(institution))])}
                  disabled={!publicKey || !institution}
                />
              </FormRow>
              <FormRow>
                <Field
                  label="Batch wallets (comma/space-separated, max 20)"
                  hint="Issue onboards the list; revoke burns their attestations. Already-approved (or empty) wallets are skipped, so a re-run is safe."
                >
                  <TextInput
                    value={batchInstitutions}
                    onChange={(e) => setBatchInstitutions(e.target.value)}
                    placeholder="WalletA, WalletB, …"
                  />
                </Field>
                <ActionButton
                  label={`Issue batch${batchWallets ? ` (${batchWallets.length})` : ''}`}
                  onClick={() => {
                    if (!publicKey || !config.state || !batchWallets) return
                    const kycMintAddress = config.state.kycMint
                    void (async () => {
                      // The batch's remaining accounts are the attestation
                      // accounts themselves, and the gate cannot create them.
                      // Make the missing ones first, in chunks that stay under
                      // the transaction size limit.
                      const missing = (
                        await Promise.all(
                          batchWallets.map((wallet) =>
                            ensureAtaInstruction(connection, wallet, kycMintAddress, publicKey, TOKEN_2022_PROGRAM_ID),
                          ),
                        )
                      ).filter((instruction): instruction is NonNullable<typeof instruction> => !!instruction)
                      for (let start = 0; start < missing.length; start += 6) {
                        const created = await send(
                          'Create attestation accounts',
                          missing.slice(start, start + 6),
                        )
                        if (!created) return
                      }
                      await send('KYC issue batch', [kycIssueBatch(publicKey, batchWallets)])
                    })()
                  }}
                  disabled={!publicKey || !batchWallets || !config.state}
                />
                <ActionButton
                  label={`Revoke batch${batchWallets ? ` (${batchWallets.length})` : ''}`}
                  variant="danger"
                  onClick={() => void send('KYC revoke batch', [kycRevokeBatch(publicKey!, batchWallets!)])}
                  disabled={!publicKey || !batchWallets}
                />
              </FormRow>
              <FormRow>
                <Field
                  label="New authority"
                  hint="Proposing records the successor and a delay; the role moves only when that key accepts."
                >
                  <TextInput value={newAuthority} onChange={(e) => setNewAuthority(e.target.value)} />
                </Field>
                <ActionButton
                  label="Propose KYC rotation"
                  variant="secondary"
                  onClick={() =>
                    void send('KYC propose authority', [
                      kycProposeAuthority(publicKey!, new PublicKey(newAuthority), 0n),
                    ])
                  }
                  disabled={!publicKey || !newAuthority}
                />
                <ActionButton
                  label="Accept pending rotation"
                  variant="secondary"
                  onClick={() => void send('KYC accept authority', [kycAcceptAuthority(publicKey!)])}
                  disabled={!publicKey}
                />
                <ActionButton
                  label="Cancel rotation"
                  variant="danger"
                  onClick={() => void send('KYC cancel authority proposal', [kycCancelAuthorityProposal(publicKey!)])}
                  disabled={!publicKey}
                />
                <ActionButton
                  label="Initialize KYC mint"
                  variant="secondary"
                  onClick={() => void send('KYC initialize', [kycInitializeMint(publicKey!)])}
                  disabled={!publicKey}
                />
              </FormRow>
              {institutionAta ? (
                <p className="empty-hint mono">institution ATA {institutionAta.toBase58()}</p>
              ) : null}
              <p className="viz-note">
                The badge above is a balance read. Attestation integrity is the gate's own check: it rejects an
                attestation that does not belong to the KYC mint, to this wallet, or that holds nothing. Send it below to
                prove a KYC-wired pool would admit this wallet — a rejected transaction is the pool refusing the swap.
              </p>
              <ActionButton
                label="Verify my attestation on-chain"
                variant="secondary"
                onClick={() => void send('KYC verify', [kycVerify(publicKey!)])}
                disabled={!publicKey}
              />
            </div>
          </Panel>
  
          <Panel
            title="Hooks escrow router"
            subtitle="The hook authority PDA owns the custody account AMM swaps pay into and pays rent for the settlement escrow. Top it up when escrow creation starts failing."
          >
            <KeyValue rows={[['Hook authority PDA', hookAuthority().toBase58()]]} />
            <FormRow>
              <Field label="Lamports">
                <TextInput value={fundLamports} onChange={(e) => setFundLamports(e.target.value)} />
              </Field>
              <ActionButton
                label="Fund hook authority"
                variant="secondary"
                onClick={() => void send('Fund hook authority', [hooksFundHookAuthority(publicKey!, BigInt(fundLamports || '0'))])}
                disabled={!publicKey}
              />
            </FormRow>
          </Panel>
        </div>

        <Panel
          title="Transfer-hook whitelist"
          subtitle="RWA mints route transfers through this hook: both sender and receiver must hold a whitelist entry whose Merkle path folds to the published root, and the transfer carries those two entries as accounts."
        >
          <FormRow>
            <Field
              label="RWA mint"
              hint="The whitelist is per mint: each issuer has its own root, pause flag and authority. Paste the mint you are administering."
            >
              <TextInput value={hookMint} onChange={(e) => setHookMint(e.target.value)} placeholder="Base58 mint address" />
            </Field>
          </FormRow>
          <KeyValue
            rows={[
              ['Config PDA', hookMintKey ? transferHookConfig(hookMintKey).toBase58() : '—'],
            ]}
          />

          <MerkleTreeVisualizer owners={whitelist} />

          <div className="form">
            <FormRow>
              <Field
                label="Whitelist (comma/space-separated pubkeys)"
                hint="Institution wallets that may send or receive RWA tokens. The tree below is built from this list."
              >
                <TextInput
                  value={whitelistInput}
                  onChange={(e) => setWhitelistInput(e.target.value)}
                  placeholder="Pubkey1, Pubkey2, …"
                />
              </Field>
            </FormRow>

            <FormRow>
              <Field
                label="Whitelist root (64 hex)"
                hint="Root of keccak(0x00 ‖ wallet) leaves folded as keccak(0x01 ‖ min ‖ max) over sorted pairs."
              >
                <TextInput value={rootHex} onChange={(e) => setRootHex(e.target.value)} />
              </Field>
              <ActionButton
                label="Update root"
                onClick={() => void send('Hook update root', [transferHookUpdateRoot(publicKey!, hookMintKey!, hexToBytes(rootHex))])}
                disabled={!publicKey || !hookMintKey || rootHex.replace(/[^0-9a-fA-F]/g, '').length !== 64}
              />
            </FormRow>

            <FormRow>
              <Field
                label="Institution wallet (entry)"
                hint={`Entry PDA ${entryOwner && hookMintKey ? transferHookWhitelistEntry(hookMintKey, entryOwner).toBase58() : '—'}`}
              >
                <TextInput
                  value={entryWallet}
                  onChange={(e) => setEntryWallet(e.target.value)}
                  placeholder="Base58 pubkey"
                />
              </Field>
              <Field
                label="Proof (hex nodes, leaf-adjacent first)"
                hint="Build it below. Leave empty for a single-member tree; a path that does not fold to the root is rejected."
              >
                <TextInput
                  value={entryProofHex}
                  onChange={(e) => setEntryProofHex(e.target.value)}
                  placeholder="comma-separated 64-hex, or empty"
                />
              </Field>
            </FormRow>
            <FormRow>
              <ActionButton
                label="Register entry"
                variant="secondary"
                onClick={() =>
                  void send('Hook set whitelist entry', [
                    transferHookSetWhitelistEntry(publicKey!, hookMintKey!, entryOwner!, entryProof!),
                  ])
                }
                disabled={!publicKey || !entryOwner || entryProof === null}
              />
              <ActionButton
                label="Close entry (delist)"
                variant="danger"
                onClick={() =>
                  void send('Hook close whitelist entry', [
                    transferHookCloseWhitelistEntry(publicKey!, hookMintKey!, entryOwner!),
                  ])
                }
                disabled={!publicKey || !entryOwner}
              />
            </FormRow>
            <hr className="divider" />
            <FormRow>
              <Field
                label="Batch entries (one per line: wallet, proof nodes)"
                hint="Max 8. Example: `WalletA, 0xabc…(64 hex), 0xdef…`; a single-member tree is just the wallet. Every path is checked against the live root before any entry is written."
              >
                <textarea
                  className="text-input"
                  rows={4}
                  value={batchEntriesText}
                  onChange={(e) => setBatchEntriesText(e.target.value)}
                  placeholder={'WalletA, 0x…, 0x…\nWalletB'}
                />
              </Field>
            </FormRow>
            <FormRow>
              <ActionButton
                label={`Register batch${batchEntries ? ` (${batchEntries.length})` : ''}`}
                variant="secondary"
                onClick={() => {
                  if (!publicKey || !batchEntries) return
                  void send('Hook set whitelist entries batch', [
                    transferHookSetWhitelistEntriesBatch(publicKey, hookMintKey!, batchEntries),
                  ])
                }}
                disabled={!publicKey || !batchEntries}
              />
            </FormRow>
            <FormRow>
              <Field label="Batch delist wallets (comma/space-separated, max 8)">
                <TextInput
                  value={batchDelistText}
                  onChange={(e) => setBatchDelistText(e.target.value)}
                  placeholder="WalletA, WalletB, …"
                />
              </Field>
              <ActionButton
                label={`Close batch${batchDelist ? ` (${batchDelist.length})` : ''}`}
                variant="danger"
                onClick={() => {
                  if (!publicKey || !batchDelist) return
                  void send('Hook close whitelist entries batch', [
                    transferHookCloseWhitelistEntriesBatch(publicKey, hookMintKey!, batchDelist),
                  ])
                }}
                disabled={!publicKey || !batchDelist}
              />
            </FormRow>

            <p className="viz-note">
              Entries are the on-chain copy of the whitelist: publishing a new root leaves them where they are, and every
              entry whose path no longer folds to it stops verifying — so re-register each institution after a rotation.
            </p>

            <FormRow>
              <ActionButton
                label="Pause transfers"
                variant="danger"
                onClick={() => void send('Hook pause', [transferHookSetPaused(publicKey!, hookMintKey!, true)])}
                disabled={!publicKey}
              />
              <ActionButton
                label="Resume transfers"
                variant="secondary"
                onClick={() => void send('Hook resume', [transferHookSetPaused(publicKey!, hookMintKey!, false)])}
                disabled={!publicKey}
              />
              <ActionButton
                label="Initialize hook"
                variant="secondary"
                onClick={() => void send('Hook initialize', [transferHookInitialize(publicKey!, hookMintKey!)])}
                disabled={!publicKey}
              />
            </FormRow>

            <FormRow>
              <Field label="New hook authority">
                <TextInput value={newAuthority} onChange={(e) => setNewAuthority(e.target.value)} />
              </Field>
              <ActionButton
                label="Propose hook rotation"
                variant="secondary"
                onClick={() =>
                  void send('Hook propose authority', [
                    transferHookProposeAuthority(publicKey!, hookMintKey!, new PublicKey(newAuthority), 0n),
                  ])
                }
                disabled={!publicKey || !newAuthority}
              />
              <ActionButton
                label="Accept pending rotation"
                variant="secondary"
                onClick={() => void send('Hook accept authority', [transferHookAcceptAuthority(publicKey!, hookMintKey!)])}
                disabled={!publicKey}
              />
              <ActionButton
                label="Cancel rotation"
                variant="danger"
                onClick={() => void send('Hook cancel authority proposal', [transferHookCancelAuthorityProposal(publicKey!, hookMintKey!)])}
                disabled={!publicKey}
              />
            </FormRow>
          </div>

          <hr className="divider" />

          <div className="form">
            <FormRow>
              <Field label="Source wallet (sender)" hint="Defaults to your wallet">
                <TextInput value={sourceWallet} onChange={(e) => setSourceWallet(e.target.value)} />
              </Field>
              <Field label="Destination wallet (recipient)">
                <TextInput value={destWallet} onChange={(e) => setDestWallet(e.target.value)} placeholder="Base58 pubkey" />
              </Field>
            </FormRow>
            {whitelist.length > 0 && sourceKey && destKey ? (
              <MerkleProofBuilder
                whitelist={whitelist}
                sourceWallet={sourceKey}
                destinationWallet={destKey}
                // The proof lives in the institution's entry PDA, so loading it
                // into the entry form is what makes a derived path registrable.
                onUseProof={(_side, proof, wallet) => {
                  setEntryWallet(wallet.toBase58())
                  setEntryProofHex(proof.join(', '))
                }}
              />
            ) : (
              <EmptyHint>
                Add whitelisted pubkeys and specify both wallets to build proofs.
              </EmptyHint>
            )}
          </div>
        </Panel>
      </div>
    </>
  )
}
