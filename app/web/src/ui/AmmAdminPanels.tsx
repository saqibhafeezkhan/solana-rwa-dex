import { useState } from 'react'
import { PublicKey, Transaction, type TransactionInstruction } from '@solana/web3.js'
import { useApp } from './useApp'
import { ActionButton, Badge, EmptyHint, Field, FormRow, KeyValue, NumberInput, Panel, StatusLine, TextInput } from './components'

/**
 * The P11 protocol-fee switch, shared by the four AMM pages. CLMM expresses the
 * cut in pips (millionths of the LP fee); the bin engines and TWAMM use basis
 * points, so the caller supplies the label and the current value.
 */
export function ProtocolFeePanel({
  feeLabel,
  feeValue,
  recipient,
  owedA,
  owedB,
  disabled,
  onSetFee,
  onCollect,
}: {
  feeLabel: string
  feeValue: number
  recipient: PublicKey
  owedA: bigint
  owedB: bigint
  disabled: boolean
  onSetFee: (fee: number, recipient: PublicKey) => void
  onCollect: () => void
}) {
  const [fee, setFee] = useState(String(feeValue))
  const [to, setTo] = useState(recipient.equals(PublicKey.default) ? '' : recipient.toBase58())

  let recipientKey: PublicKey | null = null
  try {
    recipientKey = to ? new PublicKey(to) : null
  } catch {
    recipientKey = null
  }

  return (
    <Panel
      title="Protocol fee"
      aside={feeValue > 0 ? <Badge tone="warn">on</Badge> : <Badge tone="good">off</Badge>}
      subtitle="A share of each LP fee diverted to the treasury. Off at pool creation; the accrued cut is claimed by anyone to the fixed recipient."
    >
      <KeyValue
        rows={[
          [feeLabel, feeValue.toString()],
          ['Recipient', recipient.equals(PublicKey.default) ? '—' : recipient.toBase58()],
          ['Accrued A', owedA.toString()],
          ['Accrued B', owedB.toString()],
        ]}
      />
      <div className="form">
        <FormRow>
          <Field label={feeLabel}>
            <NumberInput value={fee} onChange={(e) => setFee(e.target.value)} />
          </Field>
          <Field label="Recipient" hint="Token accounts of this wallet receive the cut">
            <TextInput value={to} onChange={(e) => setTo(e.target.value)} placeholder="Base58 pubkey" />
          </Field>
        </FormRow>
        <FormRow>
          <ActionButton
            label="Set protocol fee"
            variant="secondary"
            onClick={() => onSetFee(Number(fee) || 0, recipientKey!)}
            disabled={disabled || !recipientKey}
          />
          <ActionButton
            label="Collect protocol fees"
            variant="secondary"
            onClick={onCollect}
            disabled={disabled || (owedA === 0n && owedB === 0n)}
          />
        </FormRow>
      </div>
    </Panel>
  )
}

/**
 * A signed-but-not-fully-signed transfer, kept in localStorage so the recipient
 * can connect in their own session and add the second signature. The program
 * requires both owners to sign, and a browser wallet only signs its own key, so
 * a single-wallet `send` can never land a transfer.
 */
interface TransferRequest {
  tx: string
  from: string
  to: string
  createdAt: number
}

/**
 * The P9 transfer flow. The instruction shape differs per engine (a CLMM range,
 * a bin id, or a TWAMM LP position), so the page supplies the builder; this
 * component collects the recipient, stores the sender-signed transaction, and
 * submits it once the recipient wallet signs.
 */
export function TransferPositionPanel({
  title,
  description,
  storageKey,
  disabled,
  expectedTo,
  buildTransfer,
}: {
  title: string
  description: string
  storageKey: string
  disabled: boolean
  /** Restricts the co-signing wallet, when the page knows it up front. */
  expectedTo?: PublicKey
  buildTransfer: (recipient: PublicKey) => Promise<TransactionInstruction>
}) {
  const { connection, publicKey, wallet, notify } = useApp()
  const key = `rwadex.transfer.${storageKey}`
  const [recipient, setRecipient] = useState(() => expectedTo?.toBase58() ?? '')
  const [request, setRequest] = useState<TransferRequest | null>(() => readRequest(key))
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  let recipientKey: PublicKey | null = null
  try {
    recipientKey = recipient ? new PublicKey(recipient) : null
  } catch {
    recipientKey = null
  }

  const isRecipient =
    request !== null && publicKey !== null && publicKey.toBase58() === request.to
  const canCreate =
    !disabled && recipientKey !== null && publicKey !== null && wallet !== null && !busy
  const canSign = isRecipient && wallet !== null && publicKey !== null && !busy

  const create = async () => {
    if (!publicKey || !wallet || !recipientKey) return
    setBusy(true)
    setError(null)
    try {
      const ix = await buildTransfer(recipientKey)
      const { blockhash } = await connection.getLatestBlockhash('confirmed')
      const tx = new Transaction({ feePayer: publicKey, recentBlockhash: blockhash }).add(ix)
      const signed = (await wallet.signTransaction(tx)) as Transaction
      const stored: TransferRequest = {
        tx: toBase64(
          signed.serialize({ requireAllSignatures: false, verifySignatures: false }),
        ),
        from: publicKey.toBase58(),
        to: recipientKey.toBase58(),
        createdAt: Date.now(),
      }
      window.localStorage.setItem(key, JSON.stringify(stored))
      setRequest(stored)
      notify('pending', 'Transfer request created — connect the recipient wallet to co-sign.')
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusy(false)
    }
  }

  const signAndSubmit = async () => {
    if (!request || !wallet) return
    setBusy(true)
    setError(null)
    try {
      // A transaction's blockhash is only valid for ~90s; after that the signed
      // request can no longer land and both owners have to sign a fresh one.
      if (Date.now() - request.createdAt > 75_000) {
        throw new Error('This request has expired — discard it and create a new one.')
      }
      const tx = Transaction.from(fromBase64(request.tx))
      const signed = (await wallet.signTransaction(tx)) as Transaction
      const signature = await connection.sendRawTransaction(signed.serialize(), {
        preflightCommitment: 'confirmed',
      })
      await connection.confirmTransaction(signature)
      window.localStorage.removeItem(key)
      setRequest(null)
      notify('confirmed', `Position transferred to ${shortKey(request.to)}.`)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusy(false)
    }
  }

  const discard = () => {
    window.localStorage.removeItem(key)
    setRequest(null)
    setError(null)
  }

  return (
    <Panel title={title} subtitle={description}>
      <div className="form">
        {request ? (
          <>
            <KeyValue
              rows={[
                ['From', shortKey(request.from)],
                ['To', shortKey(request.to)],
                ['Created', new Date(request.createdAt).toLocaleString()],
              ]}
            />
            {isRecipient ? (
              <ActionButton
                label={busy ? 'Submitting…' : 'Sign & submit transfer'}
                variant="secondary"
                onClick={() => void signAndSubmit()}
                disabled={!canSign}
              />
            ) : (
              <EmptyHint>
                Connect {shortKey(request.to)} to co-sign within ~90 seconds. Both owners must sign the
                same transaction; the sender already signed this one.
              </EmptyHint>
            )}
            <ActionButton label="Discard request" variant="danger" onClick={discard} disabled={busy} />
          </>
        ) : (
          <>
            <Field
              label="Recipient"
              hint="Both wallets sign; a KYC-gated pool verifies the recipient first"
            >
              <TextInput
                value={recipient}
                onChange={(e) => setRecipient(e.target.value)}
                placeholder="Base58 pubkey"
              />
            </Field>
            <ActionButton
              label={busy ? 'Building…' : 'Create transfer request'}
              variant="secondary"
              onClick={() => void create()}
              disabled={!canCreate}
            />
          </>
        )}
        {error ? <StatusLine error={error} /> : null}
      </div>
    </Panel>
  )
}

function toBase64(bytes: Uint8Array): string {
  let binary = ''
  for (let i = 0; i < bytes.length; i++) binary += String.fromCharCode(bytes[i] ?? 0)
  return window.btoa(binary)
}

function fromBase64(value: string): Uint8Array {
  const binary = window.atob(value)
  const bytes = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i)
  return bytes
}

function readRequest(key: string): TransferRequest | null {
  try {
    const raw = window.localStorage.getItem(key)
    if (!raw) return null
    const parsed = JSON.parse(raw) as TransferRequest
    return parsed.tx && parsed.from && parsed.to ? parsed : null
  } catch {
    return null
  }
}

function shortKey(value: string): string {
  return `${value.slice(0, 6)}…${value.slice(-6)}`
}
