import { useMemo, useState } from 'react'
import { useApp } from '../useApp'
import {
  ActionButton,
  Badge,
  DataTable,
  EmptyHint,
  Field,
  FormRow,
  Panel,
  Select,
  StatusLine,
  TextInput,
} from '../components'
import { useAccountState } from '../useAccountState'
import {
  EVENT_PROGRAMS,
  PROGRAM_LABELS,
  collectTransactionEvents,
  type EventProgram,
  type ProtocolEvent,
} from '../eventFeed'
import { eventFieldLabel } from '../eventFields'

/** How many of the wallet's recent transactions the page decodes on load. */
const HISTORY_LIMIT = 12

/** One transaction and the events it emitted, in log order. */
interface EventGroup {
  key: string
  signature: string
  slot: number
  blockTime: number | null
  label?: string
  events: ProtocolEvent[]
}

/** The decoded payload of one event, shared by the flat and grouped views. */
function EventFields({ event }: { event: ProtocolEvent }) {
  if (event.fields.length === 0) {
    return (
      <p className="viz-note">
        This build has no matching field layout for this event (or its payload no longer fits one), so only the raw
        bytes are shown.
      </p>
    )
  }
  return (
    <div className="kv event-fields">
      {event.fields.map((field) => (
        <div className="kv-row" key={field.name}>
          <span>{eventFieldLabel(field.name)}</span>
          <strong className="mono">{field.value}</strong>
        </div>
      ))}
    </div>
  )
}

export function EventsPage() {
  const { connection, cluster, publicKey, events, clearEvents, sampleMode } = useApp()
  const [program, setProgram] = useState<'all' | EventProgram>('all')
  const [query, setQuery] = useState('')
  const [view, setView] = useState<'events' | 'transactions'>('events')

  // The live log only holds what this tab sent. Loading the wallet's recent
  // transactions as well means the page is not empty after a reload (and shows
  // actions this tab did not build, e.g. a keeper's unpause).
  const history = useAccountState(
    async () => {
      if (!publicKey) return []
      const entries = await connection.getSignaturesForAddress(publicKey, { limit: HISTORY_LIMIT })
      const batches = await Promise.all(
        entries.map(async (entry) => {
          try {
            return await collectTransactionEvents(connection, entry.signature)
          } catch {
            // A pruned signature (or one the RPC has not indexed yet) is not a
            // reason to fail the whole trail.
            return []
          }
        }),
      )
      return batches.flat()
    },
    [connection, publicKey?.toBase58()],
  )

  const rows = useMemo(() => {
    // The live copy wins over the historical one because only it carries the
    // action label; an event is otherwise identical.
    const byKey = new Map<string, ProtocolEvent>()
    for (const event of [...events, ...(history.state ?? [])]) {
      const existing = byKey.get(event.key)
      if (!existing || (!existing.label && event.label)) byKey.set(event.key, event)
    }
    const needle = query.trim().toLowerCase()
    return [...byKey.values()]
      .filter(
        (event) =>
          (program === 'all' || event.program === program) &&
          (needle === '' ||
            `${event.name} ${event.program} ${event.summary} ${event.label ?? ''}`.toLowerCase().includes(needle)),
      )
      .sort(
        (a, b) =>
          (b.blockTime ?? 0) - (a.blockTime ?? 0) || b.slot - a.slot || a.index - b.index,
      )
  }, [events, history.state, program, query])

  // `rows` is already newest-first with events inside a transaction in log
  // order, so the first occurrence of a signature fixes the group's position
  // and pushing preserves the emission order.
  const groups = useMemo(() => {
    const bySignature = new Map<string, EventGroup>()
    for (const event of rows) {
      const existing = bySignature.get(event.signature)
      if (existing) {
        existing.events.push(event)
        continue
      }
      bySignature.set(event.signature, {
        key: event.signature,
        signature: event.signature,
        slot: event.slot,
        blockTime: event.blockTime,
        label: event.label,
        events: [event],
      })
    }
    return [...bySignature.values()]
  }, [rows])

  const explorerUrl = (signature: string) =>
    `https://explorer.solana.com/tx/${signature}${cluster === 'mainnet-beta' ? '' : `?cluster=${cluster}`}`

  return (
    <div className="events-page">
      <Panel
        title="Event log"
        subtitle="Every typed event a transaction emitted — decoded from its `Program data:` log lines and attributed to the program that wrote them. Rows appear as soon as an action confirms."
        aside={
          <div className="proposal-actions">
            <Badge tone={history.error ? 'bad' : history.loading ? 'warn' : 'good'}>
              {history.error
                ? 'history failed'
                : history.loading
                  ? `reading ${HISTORY_LIMIT} txn…`
                  : `${rows.length} event${rows.length === 1 ? '' : 's'}`}
            </Badge>
            <ActionButton
              label="Rescan"
              variant="secondary"
              onClick={() => void history.refresh()}
              disabled={history.loading || !publicKey}
            />
            <ActionButton
              label="Clear log"
              variant="secondary"
              onClick={clearEvents}
              disabled={events.length === 0}
            />
          </div>
        }
      >
        <FormRow>
          <Field label="Program" hint="Events only; a program that emits nothing is absent.">
            <Select value={program} onChange={(event) => setProgram(event.target.value as 'all' | EventProgram)}>
              <option value="all">All programs</option>
              {EVENT_PROGRAMS.map((name) => (
                <option key={name} value={name}>
                  {PROGRAM_LABELS[name]}
                </option>
              ))}
            </Select>
          </Field>
          <Field label="Search" hint="Matches event name, program, action label and decoded details.">
            <TextInput value={query} onChange={(event) => setQuery(event.target.value)} placeholder="swap, settlement, trade 7…" />
          </Field>
          <Field
            label="View"
            hint="Events: one row each. Transactions: one row per transaction, with its events grouped in the detail."
          >
            <Select value={view} onChange={(event) => setView(event.target.value as 'events' | 'transactions')}>
              <option value="events">Events</option>
              <option value="transactions">Transactions</option>
            </Select>
          </Field>
        </FormRow>

        {sampleMode ? (
          <EmptyHint>
            Sample mode is on, so nothing is sent. Switch it off and run an action — its events land here.
          </EmptyHint>
        ) : null}
        <StatusLine error={history.error} />

        {!publicKey && events.length === 0 ? (
          <EmptyHint>Connect a wallet to see the events its transactions emitted.</EmptyHint>
        ) : rows.length === 0 ? (
          <EmptyHint>
            {history.loading
              ? 'Reading the wallet’s recent transactions…'
              : 'No protocol events in these filters yet. Run an action and its event appears here.'}
          </EmptyHint>
        ) : view === 'transactions' ? (
          <DataTable
            csvName={`rwadex-event-transactions-${publicKey ? publicKey.toBase58().slice(0, 6) : 'wallet'}`}
            empty="No protocol events."
            rows={groups}
            rowKey={(group) => group.key}
            detail={(group) => (
              <div className="event-group-detail">
                {group.events.map((event) => (
                  <div className="event-group-item" key={event.key}>
                    <div className="event-group-head">
                      <span className="event-name">{event.name}</span>
                      <Badge tone="neutral">{PROGRAM_LABELS[event.program]}</Badge>
                      <span className="event-group-summary">{event.summary || '—'}</span>
                    </div>
                    <EventFields event={event} />
                    {event.fields.length === 0 ? (
                      <p className="event-raw">
                        <code>{event.raw}</code>
                      </p>
                    ) : null}
                  </div>
                ))}
              </div>
            )}
            columns={[
              {
                header: 'Time',
                cell: (group) =>
                  group.blockTime ? new Date(group.blockTime * 1000).toLocaleTimeString() : '—',
                text: (group) =>
                  group.blockTime ? new Date(group.blockTime * 1000).toISOString() : '',
              },
              {
                header: 'Events',
                cell: (group) => (
                  <span className="event-name">
                    {group.events.map((event) => event.name).join(' · ')}
                  </span>
                ),
                text: (group) => group.events.map((event) => event.name).join(' | '),
              },
              {
                header: 'Programs',
                cell: (group) => (
                  <span className="event-group-programs">
                    {[...new Set(group.events.map((event) => event.program))].map((name) => (
                      <Badge key={name} tone="neutral">
                        {PROGRAM_LABELS[name]}
                      </Badge>
                    ))}
                  </span>
                ),
                text: (group) =>
                  [...new Set(group.events.map((event) => event.program))]
                    .map((name) => PROGRAM_LABELS[name])
                    .join(' | '),
              },
              {
                header: 'Action',
                cell: (group) => group.label ?? '—',
                text: (group) => group.label ?? '',
              },
              {
                header: 'Signature',
                cell: (group) => (
                  <a
                    className="mono"
                    href={explorerUrl(group.signature)}
                    target="_blank"
                    rel="noreferrer"
                    title={group.signature}
                  >
                    {group.signature.slice(0, 10)}…
                  </a>
                ),
                text: (group) => group.signature,
              },
            ]}
          />
        ) : (
          <DataTable
            csvName={`rwadex-events-${publicKey ? publicKey.toBase58().slice(0, 6) : 'wallet'}`}
            empty="No protocol events."
            rows={rows}
            rowKey={(row) => row.key}
            detail={(row) => (
              <div className="event-detail">
                <div className="event-detail-meta">
                  <span>
                    Program <strong>{PROGRAM_LABELS[row.program]}</strong>
                  </span>
                  <span>
                    Event <strong>{row.name}</strong>
                  </span>
                  <span>
                    Action <strong>{row.label ?? 'observed from history'}</strong>
                  </span>
                  <span>
                    Slot <strong>{row.slot.toLocaleString()}</strong>
                  </span>
                  <span>
                    Log line <strong>#{row.index}</strong>
                  </span>
                  <span>
                    Signature <strong className="mono">{row.signature}</strong>
                  </span>
                </div>

                <EventFields event={row} />

                <p className="event-raw">
                  <span>Payload after the 8-byte discriminator ({(row.raw.length - 2) / 2} bytes)</span>
                  <code>{row.raw}</code>
                </p>
              </div>
            )}
            columns={[
              {
                header: 'Time',
                cell: (row) => (row.blockTime ? new Date(row.blockTime * 1000).toLocaleTimeString() : '—'),
                text: (row) => (row.blockTime ? new Date(row.blockTime * 1000).toISOString() : ''),
              },
              {
                header: 'Event',
                cell: (row) => <span className="event-name">{row.name}</span>,
                text: (row) => row.name,
              },
              {
                header: 'Program',
                cell: (row) => <Badge tone="neutral">{PROGRAM_LABELS[row.program]}</Badge>,
                text: (row) => PROGRAM_LABELS[row.program],
              },
              {
                header: 'Action',
                cell: (row) => row.label ?? '—',
                text: (row) => row.label ?? '',
              },
              {
                header: 'Details',
                cell: (row) => row.summary || '—',
                text: (row) => row.summary,
              },
              {
                header: 'Signature',
                cell: (row) => (
                  <a
                    className="mono"
                    href={explorerUrl(row.signature)}
                    target="_blank"
                    rel="noreferrer"
                    title={row.signature}
                  >
                    {row.signature.slice(0, 10)}…
                  </a>
                ),
                text: (row) => row.signature,
              },
            ]}
          />
        )}

        <p className="viz-note">
          Events are read from the transaction log, not from account state: an event is a transition record, so one
          transaction can emit several (a routed swap emits the AMM&apos;s <code>SwapExecuted</code>, the hook&apos;s{' '}
          <code>SwapRouted</code> and settlement&apos;s <code>SettlementInitiated</code>). Expand a row (▸) to inspect the
          decoded fields and the raw payload; switch View to <strong>Transactions</strong> to read all of a transaction&apos;s
          events together. The log keeps the latest 200 rows from this tab plus the {HISTORY_LIMIT} most recent wallet
          transactions on this cluster.
        </p>
      </Panel>
    </div>
  )
}
