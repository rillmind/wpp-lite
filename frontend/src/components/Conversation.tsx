import { Fragment, useLayoutEffect, useRef, useState } from 'react'
import type { Chat, Live, Message, Reaction } from '../api/types'
import type { Recorded } from '../api/voice'
import { Avatar } from './Avatar'
import { Composer, type FileMeta } from './Composer'
import { MediaGroup, MediaView } from './MediaView'
import { MessageMenu, type MessagePick } from './MessageMenu'
import { RichText } from './RichText'
import {
  chatName,
  formatPerson,
  formatPhone,
  formatTime,
  isReadOnly,
  liveText,
  messageText,
  noticeText,
  dayLabel,
  sameDay,
  SENDER_COLORS,
  senderName,
} from './format'
import { Icon, type IconName } from './Icon'

export interface ConvState {
  jid: string
  messages: Message[]
  firstUnreadId: string | null
  hasMore: boolean
  loading: boolean
  error: string | null
  /** Esperando o celular mandar mensagens antigas. */
  pending: boolean
  /** Ordem das cores de nome nesta abertura da conversa (sorteada ao abrir). */
  palette: number[]
  /** Aberta pela busca: rola até esta mensagem em vez da primeira não lida. */
  focusId?: string
}


interface Props {
  chat: Chat | undefined
  conv: ConvState
  /** "online", "digitando…" (não guardado). */
  live: Live | undefined
  connected: boolean
  onBack: () => void
  onLoadOlder: () => Promise<void>
  onMarkRead: () => Promise<void>
  onSend: (text: string) => Promise<void>
  onSendFile: (file: File, caption: string | null, meta: FileMeta) => Promise<void>
  onSendVoice: (rec: Recorded) => Promise<void>
  /** Mensagem sendo respondida (aparece acima da caixa). */
  replyTo: Message | null
  onCancelReply: () => void
  /** Mensagem sua sendo editada. */
  editing: Message | null
  onCancelEdit: () => void
  onMessagePick: (m: Message, pick: MessagePick) => void
  /** Reagir (o mesmo emoji que já é seu tira a reação). */
  onReact: (m: Message, emoji: string) => void
  /** Abre a conversa com uma pessoa (remetente ou marcada). */
  onOpenPerson: (jid: string) => void
  /** Abre a conversa com um telefone escrito na mensagem (só dígitos, com DDI). */
  onOpenPhone: (digits: string) => void
  /** Ao abrir, já deixa o cursor na caixa de mensagem. */
  autoFocus: boolean
}

/** Dentro disso o duplo clique é do próprio controle (mídia, citação, links). */
const INTERACTIVE = 'button, [role="button"], a, audio, video, input, textarea'

/** Rola até a mensagem e pisca para achar. */
function jumpTo(id: string, behavior: ScrollBehavior = 'smooth') {
  const el = document.getElementById(`msg-${id}`)
  if (!el) return
  el.scrollIntoView({ block: 'center', behavior })
  el.classList.add('bubble--flash')
  setTimeout(() => el.classList.remove('bubble--flash'), 1200)
}

/** Primeira mensagem de uma sequência da mesma pessoa (os separadores de não lidas e de dia cortam). */
function startsRun(messages: Message[], i: number, firstUnreadId: string | null): boolean {
  const prev = messages[i - 1]
  const m = messages[i]
  return (
    !prev ||
    prev.kind === 'notice' ||
    prev.from_me ||
    prev.sender_jid !== m.sender_jid ||
    m.id === firstUnreadId ||
    !sameDay(prev.ts, m.ts)
  )
}

/** Fotos que podem entrar num grupo: sem legenda e sem ser resposta. */
function albumable(m: Message): boolean {
  return m.kind === 'image' && !!m.media && !m.body && !m.quoted_id
}

/** Tempo máximo entre uma foto e a seguinte para ficarem no mesmo grupo. */
const ALBUM_GAP_SECS = 120

/**
 * As mensagens em ordem, com as fotos mandadas em sequência pela mesma pessoa juntas (como no
 * WhatsApp). `i` é o índice da primeira em `messages`. O aviso de não lidas quebra o grupo.
 */
function groupAlbums(messages: Message[], firstUnreadId: string | null): { msgs: Message[]; i: number }[] {
  const out: { msgs: Message[]; i: number }[] = []
  messages.forEach((m, i) => {
    const last = out[out.length - 1]
    const prev = last?.msgs[last.msgs.length - 1]
    const joins =
      prev &&
      albumable(prev) &&
      albumable(m) &&
      prev.from_me === m.from_me &&
      prev.sender_jid === m.sender_jid &&
      m.ts - prev.ts <= ALBUM_GAP_SECS &&
      sameDay(prev.ts, m.ts) &&
      m.id !== firstUnreadId
    if (joins) last.msgs.push(m)
    else out.push({ msgs: [m], i })
  })
  return out
}

/** Os emojis de reação agrupados, com quantas pessoas e quem (no título). */
function Reactions({ reactions, onToggle }: { reactions: Reaction[]; onToggle?: (emoji: string) => void }) {
  const groups = new Map<string, { names: string[]; mine: boolean }>()
  for (const r of reactions) {
    const g = groups.get(r.emoji) ?? { names: [], mine: false }
    g.names.push(r.sender_jid === null ? 'Você' : r.sender_name ? formatPerson(r.sender_name) : 'Alguém')
    g.mine ||= r.sender_jid === null
    groups.set(r.emoji, g)
  }
  return (
    <span className="reactions">
      {[...groups].map(([emoji, g]) => (
        <button
          key={emoji}
          type="button"
          className="reaction"
          aria-pressed={g.mine}
          title={g.names.join(', ')}
          disabled={!onToggle}
          onClick={() => onToggle?.(emoji)}
          onDoubleClick={(e) => e.stopPropagation()}
        >
          {emoji}
          {g.names.length > 1 && <span className="reaction__count">{g.names.length}</span>}
        </button>
      ))}
    </span>
  )
}

const STATUS_ICON: Record<string, IconName> = { sent: 'check', delivered: 'checks', read: 'checks' }
/** Ícone das mensagens sem conteúdo para mostrar. */
const KIND_ICON: Record<string, IconName> = { view_once: 'camera', revoked: 'ban', unknown: 'unknown' }

export function Conversation({
  chat,
  conv,
  live,
  connected,
  onBack,
  onLoadOlder,
  onMarkRead,
  onSend,
  onSendFile,
  onSendVoice,
  replyTo,
  onCancelReply,
  editing,
  onCancelEdit,
  onMessagePick,
  onReact,
  onOpenPerson,
  onOpenPhone,
  autoFocus,
}: Props) {
  const [menu, setMenu] = useState<{ m: Message; x: number; y: number } | null>(null)

  // Cor de cada remetente, fixa enquanto a conversa está aberta. Quem aparece primeiro
  // (das mais novas para as mais antigas) pega a próxima cor da ordem sorteada; uma cor
  // só se repete quando há mais pessoas do que cores.
  const [colors, setColors] = useState<{ jid: string; bySender: Record<string, number> }>({
    jid: conv.jid,
    bySender: {},
  })
  const assigned = colors.jid === conv.jid ? colors.bySender : {}
  const missing: string[] = []
  for (let i = conv.messages.length - 1; i >= 0; i--) {
    const s = conv.messages[i].sender_jid
    if (conv.messages[i].kind !== 'notice' && !conv.messages[i].from_me && s && !(s in assigned) && !missing.includes(s)) missing.push(s)
  }
  if (colors.jid !== conv.jid || missing.length > 0) {
    const next = { ...assigned }
    for (const s of missing) next[s] = Object.keys(next).length
    setColors({ jid: conv.jid, bySender: next })
  }
  const senderColor = (s: string | null) => {
    const n = s != null ? assigned[s] : undefined
    if (n == null || conv.palette.length === 0) return undefined
    return `var(--pal-${SENDER_COLORS[conv.palette[n % conv.palette.length]]})`
  }
  const scroller = useRef<HTMLDivElement>(null)
  const positioned = useRef<string | null>(null)
  const restore = useRef<number | null>(null)
  const stick = useRef(true)
  // Rolada para cima: mostra o botão de voltar ao fim.
  const [awayFromEnd, setAwayFromEnd] = useState(false)

  // Ao abrir: rola até a primeira não lida (ou o fim). Depois: mantém no fim
  // se o usuário já estava lá, e preserva a posição ao carregar anteriores.
  useLayoutEffect(() => {
    const el = scroller.current
    if (!el) return
    // Abrindo de novo (ex.: outra mensagem da busca na mesma conversa): posiciona de novo.
    if (conv.loading) {
      positioned.current = null
      return
    }
    if (positioned.current !== conv.jid) {
      positioned.current = conv.jid
      const sep = el.querySelector<HTMLElement>('.unread-sep')
      if (conv.focusId && document.getElementById(`msg-${conv.focusId}`)) {
        stick.current = false
        jumpTo(conv.focusId, 'auto')
      } else if (sep) el.scrollTop = sep.offsetTop - el.clientHeight / 3
      else el.scrollTop = el.scrollHeight
      // Conversa curta não rola (sem evento de rolagem): o botão da anterior não pode ficar.
      setAwayFromEnd(el.scrollHeight - el.scrollTop - el.clientHeight >= 80)
      return
    }
    if (restore.current != null) {
      el.scrollTop = el.scrollHeight - restore.current
      restore.current = null
    } else if (stick.current) {
      el.scrollTop = el.scrollHeight
    }
  }, [conv])

  async function loadOlder() {
    const el = scroller.current
    if (el) restore.current = el.scrollHeight - el.scrollTop
    await onLoadOlder()
  }

  const isGroup = chat?.is_group ?? conv.jid.endsWith('@g.us')
  // No status cada mensagem é de uma pessoa: mostra quem postou, como em grupo.
  const showSender = isGroup || conv.jid === 'status@broadcast'
  const readOnly = isReadOnly(conv.jid)
  const unread = chat?.unread_count ?? 0
  const byId = new Map(conv.messages.map((m) => [m.id, m]))
  const pinned = conv.messages.filter((m) => m.pinned).at(-1)
  const canReply = (m: Message) => !readOnly && m.kind !== 'revoked'
  const who = (m: Message) => (m.from_me ? 'Você' : showSender ? senderName(m) : chat ? chatName(chat) : '')

  return (
    <section className="conversation" aria-label="Conversa">
      <header className="topbar">
        <button type="button" className="btn btn--ghost topbar__back" onClick={onBack} aria-label="Voltar">
          <Icon name="back" />
        </button>
        {chat && <Avatar jid={chat.jid} name={chatName(chat)} size="sm" zoom="button" />}
        <div className="topbar__title">
          <h2 className="topbar__name">{chat ? chatName(chat) : 'Conversa'}</h2>
          {liveText(live) ? (
            <p className={live?.typing ? 'topbar__sub topbar__sub--typing' : 'topbar__sub'}>{liveText(live)}</p>
          ) : (
            chat?.name && chat.phone && <p className="topbar__sub">{formatPhone(chat.phone)}</p>
          )}
        </div>
        {unread > 0 && (
          <button type="button" className="btn" onClick={() => void onMarkRead()} disabled={!connected}>
            Marcar como lida
          </button>
        )}
      </header>
      {pinned && (
        <button type="button" className="pinned-bar" onClick={() => jumpTo(pinned.id)}>
          <Icon name="pin" size={16} />
          <span className="pinned-bar__text">{messageText(pinned)}</span>
        </button>
      )}

      <div
        className={isGroup ? 'messages messages--group' : 'messages'}
        ref={scroller}
        onScroll={(e) => {
          const el = e.currentTarget
          stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80
          setAwayFromEnd(!stick.current)
        }}
      >
        {conv.hasMore && !conv.loading && (
          <button
            type="button"
            className="btn btn--ghost load-older"
            disabled={conv.pending}
            onClick={() => void loadOlder()}
          >
            {conv.pending
              ? 'Pedindo ao celular…'
              : conv.messages.length === 0
                ? 'Carregar mensagens'
                : 'Carregar anteriores'}
          </button>
        )}
        {!conv.hasMore && !conv.loading && conv.messages.length === 0 && (
          <p className="empty">Nenhuma mensagem.</p>
        )}
        {conv.loading && <p className="empty">Carregando…</p>}
        {conv.error && (
          <p className="empty empty--error" role="alert">
            {conv.error}
          </p>
        )}
        {groupAlbums(conv.messages, conv.firstUnreadId).map(({ msgs, i }, g, groups) => {
          // Fotos agrupadas: um balão só; hora, status e menu do balão são os da última.
          const m = msgs[msgs.length - 1]
          const album = msgs.length > 1 ? msgs : null
          // Primeira mensagem do dia: o dia vem antes dela.
          const prev = groups[g - 1]?.msgs.at(-1)
          const daySep = (!prev || !sameDay(prev.ts, msgs[0].ts)) && (
            <p className="chat-notice chat-notice--day" role="separator">
              {dayLabel(msgs[0].ts)}
            </p>
          )
          if (m.kind === 'notice') {
            return (
              <Fragment key={m.id}>
                {daySep}
                <p id={`msg-${m.id}`} className="chat-notice" title={formatTime(m.ts)}>
                  {noticeText(m)}
                </p>
              </Fragment>
            )
          }
          return (
          <Fragment key={msgs[0].id}>
            {daySep}
            {msgs[0].id === conv.firstUnreadId && (
              <div className="unread-sep" role="separator">
                <span>mensagens não lidas</span>
              </div>
            )}
            <div
              className={m.from_me ? 'msg-row msg-row--out' : 'msg-row'}
              // Dois cliques na mensagem ou no espaço ao lado dela: responder.
              onDoubleClick={(e) => {
                if (!canReply(m) || (e.target as HTMLElement).closest(INTERACTIVE)) return
                window.getSelection()?.removeAllRanges()
                onMessagePick(m, 'reply')
              }}
              // Evita que o duplo clique selecione a palavra.
              onMouseDown={(e) => {
                if (e.detail > 1 && canReply(m)) e.preventDefault()
              }}
            >
              {/* Grupo: foto de quem mandou na primeira mensagem de cada sequência dela;
                  nas seguintes, só o espaço, para os balões ficarem alinhados. */}
              {isGroup && !m.from_me && (
                <span className="msg-row__avatar">
                  {m.sender_jid && startsRun(conv.messages, i, conv.firstUnreadId) && (
                    <Avatar jid={m.sender_jid} name={senderName(m)} size="xs" zoom="button" />
                  )}
                </span>
              )}
              <div
                id={album ? undefined : `msg-${m.id}`}
                className={[
                  'bubble',
                  m.from_me ? 'bubble--out' : 'bubble--in',
                  m.media && m.kind === 'sticker' ? 'bubble--sticker' : '',
                  album ? 'bubble--album' : '',
                ].join(' ')}
                onContextMenu={(e) => {
                  e.preventDefault()
                  setMenu({ m, x: e.clientX, y: e.clientY })
                }}
              >
                {showSender &&
                  !m.from_me &&
                  (m.sender_jid ? (
                    <button
                      type="button"
                      className="bubble__sender bubble__sender--link"
                      style={{ color: senderColor(m.sender_jid) }}
                      title="Abrir conversa"
                      onClick={() => onOpenPerson(m.sender_jid!)}
                      onDoubleClick={(e) => e.stopPropagation()}
                    >
                      {senderName(m)}
                    </button>
                  ) : (
                    <span className="bubble__sender">{senderName(m)}</span>
                  ))}
                {m.quoted_id && (
                  <button type="button" className="quote" onClick={() => jumpTo(m.quoted_id!)}>
                    {byId.has(m.quoted_id) ? (
                      <>
                        <span className="quote__who">{who(byId.get(m.quoted_id)!)}</span>
                        <span className="quote__text">{messageText(byId.get(m.quoted_id)!)}</span>
                      </>
                    ) : (
                      <span className="quote__text">Mensagem citada</span>
                    )}
                  </button>
                )}
                {album ? (
                  <MediaGroup
                    chatJid={conv.jid}
                    messages={album}
                    onMenu={(pick, x, y) => setMenu({ m: pick, x, y })}
                    overlay={(pick) =>
                      pick.reactions && pick.reactions.length > 0 ? (
                        <Reactions reactions={pick.reactions} onToggle={readOnly ? undefined : (e) => onReact(pick, e)} />
                      ) : null
                    }
                  />
                ) : m.media ? (
                  <>
                    <MediaView chatJid={conv.jid} message={m} />
                    {/* Documento já mostra o nome no botão; o corpo só se for legenda. */}
                    {m.body && m.body !== m.media.file_name && (
                      <span className="bubble__text">
                        <RichText text={m.body} mentions={m.mentions} onMention={onOpenPerson} onPhone={onOpenPhone} />
                      </span>
                    )}
                  </>
                ) : (
                  <span
                    className={
                      m.kind === 'text'
                        ? 'bubble__text'
                        : `bubble__text bubble__text--media${m.kind === 'unknown' ? ' bubble__text--unknown' : ''}`
                    }
                  >
                    {m.kind === 'text' ? <RichText text={m.body ?? ''} mentions={m.mentions} onMention={onOpenPerson} onPhone={onOpenPhone} /> : (
                      <>
                        {KIND_ICON[m.kind] && <Icon name={KIND_ICON[m.kind]} size={15} className="bubble__kind" />}
                        {messageText(m)}
                      </>
                    )}
                  </span>
                )}
                {!album && m.reactions && m.reactions.length > 0 && (
                  <Reactions reactions={m.reactions} onToggle={readOnly ? undefined : (e) => onReact(m, e)} />
                )}
                <span className="bubble__meta">
                  {(album ? album.some((x) => x.starred) : m.starred) && (
                    <Icon name="star" size={13} label="Favoritada" />
                  )}
                  {m.edited && <span className="bubble__edited">editada</span>}
                  {formatTime(m.ts)}
                  {m.from_me && m.status && (
                    <span className={m.status === 'read' ? 'tick tick--read' : 'tick'} aria-label={m.status}>
                      <Icon name={STATUS_ICON[m.status]} size={15} />
                    </span>
                  )}
                </span>
              </div>
            </div>
          </Fragment>
          )
        })}
        {/* Dentro da rolagem: flutua no fim e as mensagens passam por trás. */}
        {!readOnly && (
          <Composer
            key={conv.jid}
            jid={conv.jid}
            autoFocus={autoFocus}
            disabled={!connected}
            onSend={onSend}
            onSendFile={onSendFile}
            onSendVoice={onSendVoice}
            reply={replyTo ? { who: who(replyTo), text: messageText(replyTo) } : null}
            onCancelReply={onCancelReply}
            editing={editing ? { id: editing.id, text: editing.body ?? '' } : null}
            onCancelEdit={onCancelEdit}
            onJumpToEnd={
              awayFromEnd
                ? () => scroller.current?.scrollTo({ top: scroller.current.scrollHeight, behavior: 'smooth' })
                : undefined
            }
          />
        )}
      </div>

      {readOnly && <p className="readonly-note">Status e canais são só de leitura aqui.</p>}
      {menu && (
        <MessageMenu
          message={menu.m}
          chatJid={conv.jid}
          x={menu.x}
          y={menu.y}
          onClose={() => setMenu(null)}
          onPick={(pick) => onMessagePick(menu.m, pick)}
          onReact={(emoji) => onReact(menu.m, emoji)}
        />
      )}
    </section>
  )
}
