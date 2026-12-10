import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { api, ApiError, getToken, setToken } from './api/client'
import type { Chat, ConnState, Live, Message, ServerEvent } from './api/types'
import { useEvents } from './api/useEvents'
import { hideSplash } from './api/splash'
import { useTheme } from './api/theme'
import { useReading } from './api/useReading'
import { useBackButton } from './api/mobile'
import { Settings } from './components/Settings'
import { ChatList } from './components/ChatList'
import { hintTargets, type HintTarget } from './api/hints'
import { ChatHints } from './components/ChatHints'
import { ChatMenu, type MenuAction } from './components/ChatMenu'
import type { FileMeta } from './components/Composer'
import { Confirm, type ConfirmRequest } from './components/Dialog'
import { ShortcutsDialog } from './components/ShortcutsDialog'
import { useVimKeys } from './api/keys'
import { ForwardDialog } from './components/ForwardDialog'
import { NewChatDialog } from './components/NewChatDialog'
import type { MessagePick } from './components/MessageMenu'
import { Conversation, type ConvState } from './components/Conversation'
import { Login } from './components/Login'
import { usePairing } from './api/usePairing'
import { PairingQr } from './components/PairingQr'
import {
  chatName,
  chatSection,
  copyText,
  formatPerson,
  isReadOnly,
  messageText,
  parseNotice,
  SECTION_TITLE,
  securityCode,
  shuffledPalette,
  withMentionNames,
  type Section,
} from './components/format'
import { Icon } from './components/Icon'
import { PhotoViewer } from './components/PhotoViewer'
import { Rail } from './components/Rail'
import { SearchResults, type SearchResult } from './components/SearchResults'
import type { Recorded } from './api/voice'
import { notifyState, showNotification, toggleNotify, type NotifyState } from './api/notify'
import { refreshImage } from './api/images'
import { OpenPhoto, type Photo } from './api/photo'
import { copyImage, isCancel, saveMedia, shareMedia } from './api/mediaActions'

// Marcada: abrir a conversa não envia recibo de leitura. Desmarcada (padrão): envia.
const NO_READ_KEY = 'wpp.noRead'
const TYPING_IN_LIST_KEY = 'wpp.typingInList'
const LIST_CONTACTS_KEY = 'wpp.listContacts'
/** Espera para a notificação do app vir depois da do celular. */
const NOTIFY_DELAY_MS = 1500
/** Mais velha que isso (ex.: entregue na reconexão), não notifica. */
const NOTIFY_MAX_AGE_MS = 2 * 60_000
/** Quanto esperar o celular mandar as mensagens antigas. */
const HISTORY_TIMEOUT_MS = 30_000

/** Junta mensagens antigas às da tela, sem repetir e em ordem. */
function withOlder(c: ConvState, older: Message[]): ConvState {
  const known = new Set(c.messages.map((m) => m.id))
  const fresh = older.filter((m) => !known.has(m.id))
  return { ...c, messages: [...fresh, ...c.messages].sort((a, b) => a.ts - b.ts) }
}
/** A partir de onde pedir as anteriores: a mensagem mais antiga da tela. Os avisos não contam,
 *  porque podem ser mais velhos que mensagens que ainda não vieram do celular. */
function oldestTs(messages: Message[]): number | undefined {
  return messages.find((m) => m.kind !== 'notice')?.ts
}
const STATUS_JID = 'status@broadcast'
/** Aberta pela busca: até quantas páginas (de 200) volta para achar a mensagem. */
const FOCUS_MAX_PAGES = 25
/** Espera depois da última tecla para buscar. */
const SEARCH_DELAY_MS = 250
/** Sem novo aviso de "digitando" por este tempo, considera que parou. */
const TYPING_TTL_MS = 8000

/** Depois de ressincronizar os contatos, espera a agenda chegar antes de recarregar a lista. */
const RESYNC_RELOAD_MS = 15_000

/** Quantas conversas individuais recentes acompanhar além da aberta (cada uma é um pedido ao WhatsApp). */
const WATCH_RECENT = 30

/** Conversas individuais de que pedir "online" e "digitando…" (grupos chegam sozinhos). */
function presenceTargets(chats: Chat[], selected: string | null, typingInList: boolean): string[] {
  const person = (jid: string) => !jid.endsWith('@g.us') && !isReadOnly(jid)
  const recent = typingInList
    ? chats
        .filter((c) => person(c.jid) && chatSection(c) === 'chats')
        .slice(0, WATCH_RECENT)
        .map((c) => c.jid)
    : []
  return selected && person(selected) ? [selected, ...recent.filter((j) => j !== selected)] : recent
}

function loadFlag(key: string, fallback: boolean): boolean {
  try {
    const saved = localStorage.getItem(key)
    return saved === null ? fallback : saved === '1'
  } catch {
    return false
  }
}

/** Mesma ordem do backend: fixadas primeiro, depois por atividade. */
/** Contatos da agenda e grupos sem nenhuma mensagem vão no fim da lista, em ordem de nome. */
function withContacts(chats: Chat[], contacts: Chat[]): Chat[] {
  const isContact = new Set(contacts.map((c) => c.jid))
  const active = chats.filter((c) => c.last_msg_ts != null || !isContact.has(c.jid))
  const known = new Set(active.map((c) => c.jid))
  return [...active, ...contacts.filter((c) => !known.has(c.jid))]
}

/** Contato como conversa ainda vazia (ao excluir a conversa no app, ele continua na lista). */
function blankContact(c: Chat): Chat {
  return { ...c, unread_count: 0, last_msg_ts: null, last_msg_preview: null, last_status: null, last_sender: null }
}

function byActivity(a: Chat, b: Chat): number {
  if (a.pinned !== b.pinned) return a.pinned ? -1 : 1
  return (b.last_msg_ts ?? -1) - (a.last_msg_ts ?? -1)
}

const CONN_LABEL: Record<ConnState, string> = {
  connecting: 'Conectando…',
  waiting_qr: 'Aguardando pareamento (QR no terminal)',
  connected: 'Conectado',
  disconnected: 'Reconectando…',
  logged_out: 'Sessão encerrada: pareie de novo',
}

export default function App() {
  const [token, setTokenState] = useState(getToken())
  const [authError, setAuthError] = useState<string | null>(null)

  // Com token, quem tira a tela de carregamento é o Client, quando as conversas chegam.
  useEffect(() => {
    if (!token) hideSplash()
  }, [token])

  if (!token) {
    return (
      <Login
        error={authError}
        onSubmit={(t) => {
          setToken(t)
          setAuthError(null)
          setTokenState(t)
        }}
      />
    )
  }
  return (
    <Client
      key={token}
      onUnauthorized={() => {
        setToken(null)
        setAuthError('Token inválido.')
        setTokenState(null)
      }}
    />
  )
}

function Client({ onUnauthorized }: { onUnauthorized: () => void }) {
  const [chats, setChats] = useState<Chat[]>([])
  const [conn, setConn] = useState<ConnState>('connecting')
  const [selected, setSelected] = useState<string | null>(null)
  const [conv, setConv] = useState<ConvState | null>(null)
  const [section, setSection] = useState<Section>('chats')
  const [menu, setMenu] = useState<{ chat: Chat; x: number; y: number } | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  // Conversa aberta que ainda não está na lista (sem mensagens); entra na primeira.
  const [draftChat, setDraftChat] = useState<Chat | null>(null)
  const [replyTo, setReplyTo] = useState<Message | null>(null)
  const [editing, setEditing] = useState<Message | null>(null)
  const [forwarding, setForwarding] = useState<Message | null>(null)
  const [confirm, setConfirm] = useState<ConfirmRequest | null>(null)
  const [noRead, setNoRead] = useState(() => loadFlag(NO_READ_KEY, false))
  const [typingInList, setTypingInList] = useState(() => loadFlag(TYPING_IN_LIST_KEY, true))
  const [listContacts, setListContacts] = useState(() => loadFlag(LIST_CONTACTS_KEY, true))
  const [newChatOpen, setNewChatOpen] = useState(false)
  const [settingsOpen, setSettingsOpen] = useState(false)
  // Foto de perfil ampliada.
  const [photo, setPhoto] = useState<Photo | null>(null)
  const closePhoto = useCallback(() => setPhoto(null), [])
  // Etiquetas das conversas (tecla `f`).
  const [hints, setHints] = useState<HintTarget[] | null>(null)
  const closeHints = useCallback(() => setHints(null), [])
  // Aberta por atalho de uma tecla, a conversa não põe o cursor na caixa de mensagem.
  const [focusInput, setFocusInput] = useState(true)
  const byKey = useRef(false)
  const openByKey = useCallback((open: () => void) => {
    byKey.current = true
    open()
    byKey.current = false
  }, [])
  const pickHint = useCallback((el: HTMLElement) => openByKey(() => el.click()), [openByKey])
  const appearance = useTheme()
  // Sobe quando o stream reabre: o servidor pode ter reiniciado e esquecido o que acompanhar.
  const [watchRound, setWatchRound] = useState(0)
  const [query, setQuery] = useState('')
  const [search, setSearch] = useState<{ q: string; result: SearchResult | null }>({ q: '', result: null })
  const searching = query.trim().length >= 2
  // "online" e "digitando…" por conversa; some ao recarregar (não é guardado).
  const [live, setLive] = useState<Record<string, Live>>({})
  const typingTimers = useRef(new Map<string, ReturnType<typeof setTimeout>>())
  const autoRead = !noRead
  const selectedRef = useRef(selected)
  const chatsRef = useRef<Chat[]>([])
  const [notify, setNotify] = useState<NotifyState>(notifyState)
  const notifyRef = useRef(notify)
  const convRef = useRef<ConvState | null>(null)
  useLayoutEffect(() => {
    selectedRef.current = selected
  }, [selected])
  useLayoutEffect(() => {
    chatsRef.current = chats
  }, [chats])
  useLayoutEffect(() => {
    notifyRef.current = notify
  }, [notify])
  // Clique na notificação (vem do service worker): abre a conversa.
  const selectRef = useRef<(jid: string) => void>(() => undefined)
  useEffect(() => {
    selectRef.current = select
  })
  useEffect(() => {
    if (!('serviceWorker' in navigator)) return
    const onMessage = (e: MessageEvent) => {
      if (e.data?.type === 'open-chat' && typeof e.data.jid === 'string') selectRef.current(e.data.jid)
    }
    navigator.serviceWorker.addEventListener('message', onMessage)
    return () => navigator.serviceWorker.removeEventListener('message', onMessage)
  }, [])
  useLayoutEffect(() => {
    convRef.current = conv
  }, [conv])

  const fail = useCallback(
    (e: unknown) => {
      if (e instanceof ApiError && e.status === 401) onUnauthorized()
      return e instanceof Error ? e.message : 'Erro inesperado'
    },
    [onUnauthorized],
  )

  // Contatos da agenda (por jid), para a conversa excluída no app voltar como contato.
  const contactsRef = useRef(new Map<string, Chat>())
  const loadChats = useCallback(() => {
    // Sem os contatos (erro), a lista sai só com as conversas.
    const contacts = api.contacts().catch(() => [] as Chat[])
    api
      .chats()
      .then(async (chats) => {
        const list = await contacts
        contactsRef.current = new Map(list.map((c) => [c.jid, c]))
        setChats(withContacts(chats, list))
      }, fail)
      .finally(hideSplash)
  }, [fail])

  const openChat = useCallback(
    async (jid: string, focusId?: string) => {
      const palette = shuffledPalette()
      setConv({
        jid,
        messages: [],
        firstUnreadId: null,
        hasMore: false,
        loading: true,
        error: null,
        pending: false,
        palette,
      })
      try {
        // Abre com o que está guardado e visível: na primeira vez, só as não lidas.
        const page = await api.messages(jid)
        let { messages, has_more: hasMore } = page
        // Aberta pela busca: vai buscando as anteriores (no banco local) até chegar nela.
        for (let i = 0; focusId && hasMore && i < FOCUS_MAX_PAGES; i++) {
          if (messages.some((m) => m.id === focusId) || messages.length === 0) break
          const older = await api.messages(jid, { before: messages[0].ts + 1, limit: 200 })
          const known = new Set(messages.map((m) => m.id))
          const fresh = older.messages.filter((m) => !known.has(m.id))
          if (fresh.length === 0) break
          messages = [...fresh, ...messages].sort((a, b) => a.ts - b.ts)
          hasMore = older.has_more
        }
        if (selectedRef.current !== jid) return
        setConv({
          jid,
          messages,
          firstUnreadId: page.first_unread_id,
          hasMore,
          loading: false,
          error: null,
          pending: false,
          palette,
          focusId,
        })
      } catch (e) {
        const error = fail(e)
        setConv((c) => (c?.jid === jid ? { ...c, loading: false, error } : c))
      }
    },
    [fail],
  )

  useEffect(loadChats, [loadChats])

  // Busca no banco local, um pouco depois da última tecla.
  useEffect(() => {
    const q = query.trim()
    if (q.length < 2) return
    const ctrl = new AbortController()
    const t = setTimeout(() => {
      api.search(q, ctrl.signal).then(
        (result) => setSearch({ q, result }),
        (e) => {
          if (!ctrl.signal.aborted) setNotice(fail(e))
        },
      )
    }, SEARCH_DELAY_MS)
    return () => {
      clearTimeout(t)
      ctrl.abort()
    }
  }, [query, fail])

  const markRead = useCallback(
    async (jid: string) => {
      try {
        const chat = await api.markRead(jid)
        setChats((cs) => cs.map((c) => (c.jid === jid ? chat : c)))
      } catch (e) {
        fail(e)
      }
    },
    [fail],
  )

  const [markingAll, setMarkingAll] = useState(false)
  /** "Marcar todas como lidas" da aba Não lidas: um pedido por conversa, todos em paralelo. */
  async function markAllRead() {
    setMarkingAll(true)
    const jids = chats.filter((c) => chatSection(c) === 'chats' && c.unread_count > 0).map((c) => c.jid)
    await Promise.all(jids.map((jid) => markRead(jid)))
    setMarkingAll(false)
  }

  // Chegaram as mensagens antigas pedidas ao celular: busca as que ficaram antes da tela.
  const onHistoryLoaded = useCallback(
    async (chatJid: string, count: number) => {
      if (selectedRef.current !== chatJid) return
      try {
        const before = convRef.current?.jid === chatJid ? oldestTs(convRef.current.messages) : undefined
        const page = await api.messages(chatJid, { before, limit: 50 })
        setConv((c) =>
          c?.jid === chatJid
            ? { ...withOlder(c, page.messages), pending: false, hasMore: count > 0 && c.hasMore }
            : c,
        )
      } catch (e) {
        fail(e)
      }
    },
    [fail],
  )

  const onEvent = useCallback(
    (ev: ServerEvent) => {
      switch (ev.type) {
        case 'connection.state':
          setConn(ev.data.state)
          break
        case 'chat.updated':
          // Excluída no app: só volta para a lista quando chegar mensagem nova (ou, se for um
          // contato da agenda, fica como conversa vazia, no fim).
          setChats((cs) => {
            const rest = cs.filter((c) => c.jid !== ev.data.jid)
            if (!ev.data.deleted) return [ev.data, ...rest].sort(byActivity)
            const contact = contactsRef.current.get(ev.data.jid)
            return contact ? withContacts(rest, [blankContact(contact)]) : rest
          })
          break
        case 'chat.typing': {
          const { chat_jid, sender_name, typing } = ev.data
          setTyping(chat_jid, typing ? { kind: typing, who: sender_name } : undefined)
          break
        }
        case 'chat.presence': {
          const { chat_jid, online, last_seen } = ev.data
          setLive((l) => ({
            ...l,
            [chat_jid]: { ...l[chat_jid], online, lastSeen: last_seen ?? l[chat_jid]?.lastSeen },
          }))
          break
        }
        case 'message.new': {
          const m = ev.data
          const isNotice = m.kind === 'notice'
          if (isNotice) {
            // Aviso da conversa: só aparece nela, sem notificar nem marcar como lida.
            const type = parseNotice(m)?.type
            if (type === 'picture' || type === 'picture_removed') {
              refreshImage(api.avatarPath(m.chat_jid))
              refreshImage(api.picturePath(m.chat_jid))
            }
          } else {
            // Mandou: parou de digitar.
            if (!m.from_me) setTyping(m.chat_jid, undefined)
            maybeNotify(m)
          }
          setConv((c) => {
            if (!c || c.jid !== m.chat_jid || c.messages.some((x) => x.id === m.id)) return c
            return { ...c, messages: [...c.messages, m] }
          })
          if (autoRead && !isNotice && !m.from_me && m.chat_jid === selectedRef.current && document.visibilityState === 'visible') {
            void markRead(m.chat_jid)
          }
          break
        }
        case 'chat.deleted': {
          // Apagada no celular ou excluída aqui: sai da lista e, se estava aberta, fecha.
          const { jid } = ev.data
          setChats((cs) => cs.filter((c) => c.jid !== jid))
          if (selectedRef.current === jid) {
            selectedRef.current = null
            setSelected(null)
            setConv(null)
          }
          break
        }
        case 'history.loaded':
          void onHistoryLoaded(ev.data.chat_jid, ev.data.count)
          break
        case 'message.updated': {
          const m = ev.data
          setConv((c) =>
            c && c.jid === m.chat_jid ? { ...c, messages: c.messages.map((x) => (x.id === m.id ? m : x)) } : c,
          )
          break
        }
        case 'message.deleted': {
          const { chat_jid, id } = ev.data
          setConv((c) => (c && c.jid === chat_jid ? { ...c, messages: c.messages.filter((x) => x.id !== id) } : c))
          setReplyTo((r) => (r?.id === id ? null : r))
          break
        }
        case 'message.status': {
          const { chat_jid, ids, status } = ev.data
          setConv((c) =>
            c && c.jid === chat_jid
              ? { ...c, messages: c.messages.map((m) => (ids.includes(m.id) ? { ...m, status } : m)) }
              : c,
          )
          break
        }
      }
    },
    [autoRead, markRead, onHistoryLoaded],
  )

  /** Liga ou desliga o "digitando…" de uma conversa; sem renovação, some sozinho. */
  function setTyping(jid: string, typing: Live['typing']) {
    const timers = typingTimers.current
    clearTimeout(timers.get(jid))
    timers.delete(jid)
    if (typing) timers.set(jid, setTimeout(() => setTyping(jid, undefined), TYPING_TTL_MS))
    setLive((l) => (l[jid]?.typing === typing ? l : { ...l, [jid]: { ...l[jid], typing } }))
  }

  const onResync = useCallback(() => {
    loadChats()
    setWatchRound((n) => n + 1)
    if (selectedRef.current) void openChat(selectedRef.current)
  }, [loadChats, openChat])

  const stream = useEvents(onEvent, onResync)
  // Sem estar online o WhatsApp não manda "digitando…": conta como lendo mesmo sem conversa aberta.
  useReading(selected !== null || typingInList)

  const watchKey = presenceTargets(chats, selected, typingInList).join(' ')
  useEffect(() => {
    if (conn !== 'connected') return
    void api.watch(watchKey ? watchKey.split(' ') : []).catch(() => undefined)
  }, [watchKey, conn, watchRound])

  const closeChat = useCallback(() => {
    selectedRef.current = null
    setSelected(null)
    setConv(null)
    setReplyTo(null)
    setEditing(null)
  }, [])

  // Voltar do celular: fecha o que estiver por cima, um passo por vez, até a tela inicial
  // (lista de conversas); dali não faz nada, para não sair do app.
  useBackButton(() => {
    if (photo) setPhoto(null)
    else if (confirm) setConfirm(null)
    else if (forwarding) setForwarding(null)
    else if (menu) setMenu(null)
    else if (settingsOpen) setSettingsOpen(false)
    else if (selected) closeChat()
    else if (section !== 'chats') setSection('chats')
  })

  // Esc dentro de uma conversa, um passo por vez: desmarca a resposta (o foco fica na
  // caixa); depois sai da caixa de mensagem; depois volta para a tela inicial.
  const replying = replyTo !== null || editing !== null
  useEffect(() => {
    if (!selected) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.isComposing) return
      const typing = document.activeElement?.classList.contains('composer__input') ?? false
      if (replying) {
        setReplyTo(null)
        setEditing(null)
        // Extensões de teclado (ex.: Vimium) tiram o foco da caixa no mesmo Esc, antes
        // daqui: devolve o cursor, que é o que este primeiro Esc deve deixar.
        setTimeout(() => document.querySelector<HTMLTextAreaElement>('.composer__input')?.focus(), 0)
      } else if (typing) (document.activeElement as HTMLElement).blur()
      else closeChat()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [selected, replying, closeChat])

  // Atalhos: Ctrl+K (ou ⌘K) vai para a busca; Alt+↑/↓ abre a conversa de cima/de baixo
  // na lista da seção atual.
  const selectStep = useRef<(step: number) => void>(() => undefined)
  useEffect(() => {
    selectStep.current = (step) => {
      if (visible.length === 0) return
      const at = visible.findIndex((c) => c.jid === selectedRef.current)
      const next = at < 0 ? (step > 0 ? 0 : visible.length - 1) : at + step
      const chat = visible[Math.max(0, Math.min(visible.length - 1, next))]
      if (chat.jid === selectedRef.current) return
      select(chat.jid)
      // A lista acompanha a conversa aberta.
      setTimeout(() => document.querySelector('.chat-item[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' }))
    }
  })
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.isComposing) return
      if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === 'k') {
        const search = document.querySelector<HTMLInputElement>('.search__input')
        if (!search) return
        e.preventDefault()
        search.focus()
        search.select()
      } else if (e.altKey && !e.ctrlKey && !e.metaKey && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
        e.preventDefault()
        selectStep.current(e.key === 'ArrowUp' ? -1 : 1)
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])

  // Atalhos de uma tecla, no estilo vim (ver api/keys.ts); `?` mostra a lista.
  const [helpOpen, setHelpOpen] = useState(false)
  const focusComposer = () => document.querySelector<HTMLTextAreaElement>('.composer__input')?.focus()
  useVimKeys({
    insert: focusComposer,
    search: () => {
      const search = document.querySelector<HTMLInputElement>('.search__input')
      search?.focus()
      search?.select()
    },
    scroll: (move) => {
      const el = document.querySelector<HTMLElement>('.messages')
      if (!el) return
      const half = el.clientHeight / 2
      if (move === 'top') el.scrollTo({ top: 0, behavior: 'smooth' })
      else if (move === 'bottom') el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' })
      else {
        const by = { down: 80, up: -80, halfDown: half, halfUp: -half }[move]
        el.scrollBy({ top: by, behavior: move.startsWith('half') ? 'smooth' : 'auto' })
      }
    },
    step: (step) => openByKey(() => selectStep.current(step)),
    hints: () => {
      const targets = hintTargets()
      if (targets.length > 0) setHints(targets)
    },
    back: () => {
      if (selected) closeChat()
    },
    reply: () => {
      if (!conv || !selected || isReadOnly(selected)) return
      const last = conv.messages.findLast((m) => m.kind !== 'revoked' && m.kind !== 'notice')
      if (!last) return
      setEditing(null)
      setReplyTo(last)
      setTimeout(focusComposer, 0)
    },
    help: () => setHelpOpen(true),
  })

  const closeMenu = useCallback(() => setMenu(null), [])

  // Aviso curto quando uma ação do menu falha (ex.: WhatsApp desconectado).
  useEffect(() => {
    if (!notice) return
    const t = setTimeout(() => setNotice(null), 4000)
    return () => clearTimeout(t)
  }, [notice])

  async function pickAction(chat: Chat, pick: MenuAction) {
    if (pick.action === 'read') return markRead(chat.jid)
    if (pick.action === 'delete') {
      return setConfirm({
        title: 'Excluir conversa?',
        text: 'A conversa some do app e volta só com as mensagens novas. Nada é apagado no celular nem do banco.',
        confirmLabel: 'Excluir conversa',
        onConfirm: () => void deleteChat(chat.jid),
      })
    }
    try {
      const updated = await api.action(chat.jid, pick.action, pick.action === 'mute' ? pick.hours : undefined)
      setChats((cs) => cs.map((c) => (c.jid === updated.jid ? updated : c)).sort(byActivity))
    } catch (e) {
      setNotice(fail(e))
    }
  }

  async function deleteChat(jid: string) {
    try {
      await api.action(jid, 'delete')
      setChats((cs) => cs.filter((c) => c.jid !== jid))
      if (selectedRef.current === jid) closeChat()
    } catch (e) {
      setNotice(fail(e))
    }
  }

  // Status é uma conversa só: o botão abre ela direto.
  function chooseSection(s: Section) {
    setSection(s)
    if (s === 'status' && chats.some((c) => c.jid === STATUS_JID)) select(STATUS_JID)
  }

  // Notificação do app: só depois que o WhatsApp já avisou o celular (que toca e vibra
  // por conta própria), e só quando você não está olhando aquela conversa.
  function maybeNotify(m: Message) {
    if (notifyRef.current !== 'on' || m.from_me || isReadOnly(m.chat_jid)) return
    // Mensagens velhas que chegam de uma vez ao reconectar não viram notificação.
    if (Date.now() - m.ts * 1000 > NOTIFY_MAX_AGE_MS) return
    const chat = chatsRef.current.find((c) => c.jid === m.chat_jid)
    // Silenciadas e arquivadas (no app ou no celular) não notificam.
    if (chat?.muted || chat?.archived) return
    setTimeout(() => {
      const watching =
        selectedRef.current === m.chat_jid && document.visibilityState === 'visible' && document.hasFocus()
      if (watching) return
      const sender = m.sender_name ? formatPerson(m.sender_name) : null
      const title = chat ? chatName(chat) : (sender ?? 'Nova mensagem')
      const text = messageText(m)
      const body = chat?.is_group && sender ? `${sender}: ${text}` : text
      void showNotification(title, body, m.chat_jid).catch(() => undefined)
    }, NOTIFY_DELAY_MS)
  }

  async function onToggleNotify() {
    const next = await toggleNotify()
    setNotify(next)
    if (next === 'denied') setNotice('O navegador bloqueou as notificações: libere nas permissões do site.')
  }

  function select(jid: string, focusId?: string) {
    if (jid !== selectedRef.current) {
      setReplyTo(null)
      setEditing(null)
    }
    selectedRef.current = jid
    setSelected(jid)
    setFocusInput(!byKey.current)
    void openChat(jid, focusId)
    const chat = chats.find((c) => c.jid === jid)
    if (autoRead && chat && chat.unread_count > 0 && conn === 'connected') void markRead(jid)
  }

  /** Abre a conversa com uma pessoa (clicada num grupo) ou com um telefone escrito numa
   *  mensagem, mesmo que ainda não exista. */
  async function openPerson(who: { jid: string } | { phone: string }) {
    try {
      const chat = await ('jid' in who ? api.personChat(who.jid) : api.phoneChat(who.phone))
      if (!chats.some((c) => c.jid === chat.jid)) setDraftChat(chat)
      select(chat.jid)
    } catch (e) {
      setNotice(fail(e))
    }
  }

  /** Resultado da busca: a conversa pode não estar na lista carregada (ex.: muito antiga). */
  function openFound(chat: Chat | null, jid: string, focusId?: string) {
    if (chat && !chats.some((c) => c.jid === chat.jid)) setDraftChat(chat)
    select(jid, focusId)
  }

  async function loadOlder() {
    if (!conv || conv.pending) return
    const jid = conv.jid
    try {
      const out = await api.loadOlder(jid, oldestTs(conv.messages))
      setConv((c) =>
        c?.jid === jid
          ? {
              ...withOlder(c, out.messages),
              pending: out.requested,
              // Nada guardado e nada a pedir: chegou ao começo.
              hasMore: out.requested || out.messages.length > 0,
            }
          : c,
      )
      if (out.requested) {
        // Celular desligado ou sem rede: não espera para sempre.
        setTimeout(() => {
          const c = convRef.current
          if (c?.jid !== jid || !c.pending) return
          setNotice('O celular não respondeu. Tente de novo com ele ligado e com internet.')
          setConv((cur) => (cur?.jid === jid ? { ...cur, pending: false } : cur))
        }, HISTORY_TIMEOUT_MS)
      }
    } catch (e) {
      setNotice(fail(e))
    }
  }



  /** Aplica a versão nova da mensagem (ou a remove) na conversa aberta. */
  function applyMessage(chatJid: string, id: string, updated: Message | null) {
    setConv((c) =>
      c?.jid === chatJid
        ? {
            ...c,
            messages: updated
              ? c.messages.map((x) => (x.id === id ? updated : x))
              : c.messages.filter((x) => x.id !== id),
          }
        : c,
    )
  }

  async function runMessageAction(m: Message, action: string, days?: number) {
    try {
      const updated = await api.messageAction(m.chat_jid, m.id, action, days)
      applyMessage(m.chat_jid, m.id, updated)
    } catch (e) {
      setNotice(fail(e))
    }
  }

  /** Reage; o mesmo emoji que já é seu tira a reação. */
  async function react(m: Message, emoji: string) {
    const mine = m.reactions?.find((r) => r.sender_jid === null)?.emoji
    try {
      const updated = await api.react(m.chat_jid, m.id, mine === emoji ? '' : emoji)
      if (updated) applyMessage(m.chat_jid, m.id, updated)
    } catch (e) {
      setNotice(fail(e))
    }
  }

  async function copy(text: string, what: string) {
    try {
      await copyText(text)
      setNotice(`${what} copiado`)
    } catch (e) {
      setNotice(e instanceof Error ? e.message : 'Não foi possível copiar')
    }
  }

  async function mediaAction(run: () => Promise<void>, done?: string) {
    try {
      await run()
      if (done) setNotice(done)
    } catch (e) {
      if (!isCancel(e)) setNotice(e instanceof Error ? e.message : fail(e))
    }
  }

  function messagePick(m: Message, pick: MessagePick) {
    switch (pick) {
      case 'reply':
        setEditing(null)
        return setReplyTo(m)
      case 'edit':
        setReplyTo(null)
        return setEditing(m)
      case 'copy':
        return void copy(withMentionNames(m.body ?? '', m.mentions), 'Texto')
      case 'copy_code': {
        const code = securityCode(m.body)
        return code ? void copy(code, 'Código') : undefined
      }
      case 'download':
        return void mediaAction(() => saveMedia(m))
      case 'share':
        return void mediaAction(() => shareMedia(m))
      case 'copy_media':
        return void mediaAction(() => copyImage(m), 'Imagem copiada')
      case 'forward':
        return setForwarding(m)
      case 'pin1':
        return void runMessageAction(m, 'pin', 1)
      case 'pin7':
        return void runMessageAction(m, 'pin', 7)
      case 'pin30':
        return void runMessageAction(m, 'pin', 30)
      case 'unpin':
      case 'star':
      case 'unstar':
        return void runMessageAction(m, pick)
      case 'delete_me':
        return setConfirm({
          title: 'Excluir para mim?',
          text: 'A mensagem some daqui e do seu celular. Os outros continuam vendo.',
          confirmLabel: 'Excluir para mim',
          onConfirm: () => void runMessageAction(m, 'delete_me'),
        })
      case 'delete_all':
        return setConfirm({
          title: 'Excluir para todos?',
          text: 'A mensagem é apagada para todos na conversa. Não dá para desfazer.',
          confirmLabel: 'Excluir para todos',
          onConfirm: () => void runMessageAction(m, 'delete_all'),
        })
      case 'report':
        return setConfirm({
          title: 'Denunciar ao WhatsApp?',
          text: 'Esta mensagem é enviada ao WhatsApp para análise. Quem mandou não é avisado.',
          confirmLabel: 'Denunciar',
          onConfirm: () =>
            void api.messageAction(m.chat_jid, m.id, 'report').then(
              () => setNotice('Mensagem denunciada'),
              (e) => setNotice(fail(e)),
            ),
        })
    }
  }

  async function forwardTo(to: string[]) {
    if (!forwarding) return
    try {
      await api.forward(forwarding.chat_jid, forwarding.id, to)
      setNotice(to.length > 1 ? `Encaminhada para ${to.length} conversas` : 'Encaminhada')
    } catch (e) {
      throw new Error(fail(e))
    }
  }

  async function sendFile(file: File, caption: string | null, meta: FileMeta) {
    if (!selected) return
    const jid = selected
    try {
      const m = await api.sendMedia(jid, file, { caption, ...meta })
      setConv((c) =>
        c?.jid === jid && !c.messages.some((x) => x.id === m.id) ? { ...c, messages: [...c.messages, m] } : c,
      )
    } catch (e) {
      throw new Error(fail(e))
    }
  }

  async function sendVoice(rec: Recorded) {
    if (!selected) return
    const jid = selected
    try {
      const m = await api.sendMedia(jid, rec.blob, { seconds: rec.seconds, voice: true, waveform: rec.waveform })
      setConv((c) =>
        c?.jid === jid && !c.messages.some((x) => x.id === m.id) ? { ...c, messages: [...c.messages, m] } : c,
      )
    } catch (e) {
      throw new Error(fail(e))
    }
  }

  async function send(text: string) {
    if (!selected) return
    const jid = selected
    if (editing?.chat_jid === jid) {
      try {
        const updated = await api.edit(jid, editing.id, text)
        if (updated) applyMessage(jid, editing.id, updated)
        setEditing(null)
      } catch (e) {
        throw new Error(fail(e))
      }
      return
    }
    // A resposta sai já da tela: a próxima mensagem (escrita enquanto esta envia) não é resposta.
    const quoted = replyTo?.chat_jid === jid ? replyTo.id : null
    setReplyTo(null)
    try {
      const m = await api.send(jid, text, quoted)
      setConv((c) =>
        c?.jid === jid && !c.messages.some((x) => x.id === m.id) ? { ...c, messages: [...c.messages, m] } : c,
      )
    } catch (e) {
      throw new Error(fail(e))
    }
  }

  function saveFlag(key: string, value: boolean) {
    try {
      localStorage.setItem(key, value ? '1' : '0')
    } catch {
      // Preferência vale só nesta aba.
    }
  }

  function toggleNoRead() {
    setNoRead(!noRead)
    saveFlag(NO_READ_KEY, !noRead)
  }

  /** Devolve o erro, ou `null` se o pedido foi aceito. */
  async function resyncContacts(): Promise<string | null> {
    try {
      await api.resyncContacts()
      // A agenda chega aos poucos depois do pedido: recarrega a lista para os contatos novos.
      setTimeout(loadChats, RESYNC_RELOAD_MS)
      return null
    } catch (e) {
      return fail(e)
    }
  }

  function toggleListContacts() {
    setListContacts(!listContacts)
    saveFlag(LIST_CONTACTS_KEY, !listContacts)
  }

  /** "Nova conversa": abre a conversa com o contato escolhido, mesmo que ainda não exista. */
  function startChat(chat: Chat) {
    setNewChatOpen(false)
    if (!chats.some((c) => c.jid === chat.jid)) setDraftChat(chat)
    select(chat.jid)
  }

  function toggleTypingInList() {
    setTypingInList(!typingInList)
    saveFlag(TYPING_IN_LIST_KEY, !typingInList)
  }

  const visible = useMemo(() => {
    // Contato da agenda sem nenhuma mensagem: só aparece com a opção ligada (ou aberto).
    const shown = (c: Chat) =>
      listContacts || c.last_msg_ts != null || c.jid === selected || !contactsRef.current.has(c.jid)
    return section === 'unread'
      ? // A conversa aberta fica na lista até sair dela: senão sumiria assim que é lida.
        chats.filter((c) => chatSection(c) === 'chats' && (c.unread_count > 0 || c.jid === selected))
      : chats.filter((c) => chatSection(c) === section && shown(c))
  }, [chats, section, selected, listContacts])
  const unread = useMemo(() => {
    const n: Record<Section, number> = { chats: 0, unread: 0, archived: 0, status: 0, channels: 0 }
    for (const c of chats) if (c.unread_count > 0) n[chatSection(c)] += 1
    return n
  }, [chats])
  // Contador no ícone do app instalado e no título da aba: conversas com não lidas, sem as
  // silenciadas e arquivadas (que também não notificam), status e canais.
  const badge = useMemo(
    () => chats.filter((c) => c.unread_count > 0 && !c.muted && chatSection(c) === 'chats').length,
    [chats],
  )
  useEffect(() => {
    document.title = badge > 0 ? `(${badge}) WhatsApp Lite` : 'WhatsApp Lite'
    const nav = navigator as Navigator & {
      setAppBadge?: (n?: number) => Promise<void>
      clearAppBadge?: () => Promise<void>
    }
    const done = badge > 0 ? nav.setAppBadge?.(badge) : nav.clearAppBadge?.()
    done?.catch(() => undefined)
  }, [badge])

  const connClass = stream !== 'open' ? 'warn' : conn === 'connected' ? 'ok' : conn === 'disconnected' || conn === 'connecting' ? 'warn' : 'err'
  const connText = stream !== 'open' ? 'Servidor desconectado…' : CONN_LABEL[conn]

  return (
    <OpenPhoto value={setPhoto}>
    <div className={selected ? 'app app--chat-open' : 'app'}>
      <Rail
        section={section}
        unread={unread}
        onSection={chooseSection}
        conn={{ level: connClass, text: connText }}
        notify={notify}
        onToggleNotify={() => void onToggleNotify()}
        onSettings={() => setSettingsOpen(true)}
      />
      <aside className="sidebar">
        <header className="topbar">
          <h1 className="topbar__title">{SECTION_TITLE[section]}</h1>
          {section === 'unread' && unread.chats > 0 && (
            <button
              type="button"
              className="btn"
              onClick={() => void markAllRead()}
              disabled={markingAll || conn !== 'connected' || stream !== 'open'}
            >
              Marcar todas como lidas
            </button>
          )}
        </header>
        <div className="search">
          <input
            className="search__input"
            type="search"
            value={query}
            placeholder="Buscar conversa ou mensagem"
            aria-label="Buscar conversa ou mensagem"
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key !== 'Escape') return
              // Esc na busca: limpa (e não fecha a conversa aberta).
              e.stopPropagation()
              if (query) setQuery('')
              else e.currentTarget.blur()
            }}
          />
          {/* Aparece sempre que há texto, com ou sem foco na busca. */}
          {query && (
            <button
              type="button"
              className="search__clear"
              aria-label="Apagar busca"
              title="Apagar busca"
              onClick={() => setQuery('')}
            >
              <Icon name="close" size={16} />
            </button>
          )}
        </div>
        {searching ? (
          <SearchResults
            query={query}
            result={search.q === query.trim() ? search.result : null}
            loading={search.q !== query.trim()}
            chats={chats}
            onOpenChat={(c) => openFound(c, c.jid)}
            onOpenMessage={(m) => openFound(null, m.chat_jid, m.id)}
          />
        ) : (
          <ChatList
            chats={visible}
            selected={selected}
            onSelect={select}
            onMenu={(chat, x, y) => setMenu({ chat, x, y })}
            live={live}
            typingInList={typingInList}
            empty={section === 'unread' ? 'Nenhuma conversa não lida.' : undefined}
          />
        )}
        {section === 'chats' && !query && (
          <button
            type="button"
            className="new-chat"
            aria-label="Nova conversa"
            title="Nova conversa"
            onClick={() => setNewChatOpen(true)}
          >
            <Icon name="plus" size={20} />
          </button>
        )}
        {newChatOpen && <NewChatDialog onPick={startChat} onClose={() => setNewChatOpen(false)} />}
        {menu && (
          <ChatMenu
            chat={menu.chat}
            x={menu.x}
            y={menu.y}
            onClose={closeMenu}
            onPick={(pick) => void pickAction(menu.chat, pick)}
          />
        )}
        {forwarding && (
          <ForwardDialog chats={chats} onSend={forwardTo} onClose={() => setForwarding(null)} />
        )}
        {confirm && <Confirm req={confirm} onClose={() => setConfirm(null)} />}
        {helpOpen && <ShortcutsDialog onClose={() => setHelpOpen(false)} />}
        {notice && (
          <p className="notice" role="alert">
            {notice}
          </p>
        )}
      </aside>

      <main className="main">
        {conv ? (
          <Conversation
            chat={chats.find((c) => c.jid === conv.jid) ?? (draftChat?.jid === conv.jid ? draftChat : undefined)}
            conv={conv}
            live={live[conv.jid]}
            connected={conn === 'connected' && stream === 'open'}
            onBack={closeChat}
            onLoadOlder={loadOlder}
            onMarkRead={() => markRead(conv.jid)}
            onSend={send}
            onSendFile={sendFile}
            onSendVoice={sendVoice}
            replyTo={replyTo?.chat_jid === conv.jid ? replyTo : null}
            onCancelReply={() => setReplyTo(null)}
            editing={editing?.chat_jid === conv.jid ? editing : null}
            onCancelEdit={() => setEditing(null)}
            onMessagePick={messagePick}
            onReact={(m, emoji) => void react(m, emoji)}
            onOpenPerson={(jid) => void openPerson({ jid })}
            onOpenPhone={(phone) => void openPerson({ phone })}
            autoFocus={focusInput}
          />
        ) : conn === 'waiting_qr' ? (
          <MainPairing />
        ) : (
          <p className="empty empty--center">Selecione uma conversa.</p>
        )}
      </main>
      {settingsOpen && (
        <Settings
          theme={appearance.theme}
          onTheme={appearance.setTheme}
          mode={appearance.mode}
          onMode={appearance.setMode}
          noRead={noRead}
          onToggleNoRead={toggleNoRead}
          typingInList={typingInList}
          onToggleTypingInList={toggleTypingInList}
          listContacts={listContacts}
          onToggleListContacts={toggleListContacts}
          onResyncContacts={resyncContacts}
          onClose={() => setSettingsOpen(false)}
        />
      )}
      {hints && <ChatHints targets={hints} onPick={pickHint} onClose={closeHints} />}
      {photo && <PhotoViewer photo={photo} onClose={closePhoto} />}
    </div>
    </OpenPhoto>
  )
}

function MainPairing() {
  const pairing = usePairing()
  return (
    <div className="main__center">
      <PairingQr svg={pairing?.qr_svg ?? null} />
    </div>
  )
}
