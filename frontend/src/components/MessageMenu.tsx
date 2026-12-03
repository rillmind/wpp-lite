import { useState } from 'react'
import { canCopyImage, canShareMedia } from '../api/mediaActions'
import type { Message } from '../api/types'
import { isReadOnly, securityCode } from './format'
import { Menu, type MenuItem } from './Menu'

export type MessagePick =
  | 'reply'
  | 'edit'
  | 'copy'
  | 'copy_code'
  | 'download'
  | 'share'
  | 'copy_media'
  | 'forward'
  | 'pin1'
  | 'pin7'
  | 'pin30'
  | 'unpin'
  | 'star'
  | 'unstar'
  | 'delete_me'
  | 'delete_all'
  | 'report'

/** O WhatsApp só deixa apagar para todos até ~2,5 dias depois (o backend confere). */
const REVOKE_WINDOW_SECS = 60 * 3600
/** E editar, até 15 minutos depois. */
const EDIT_WINDOW_SECS = 15 * 60

interface Props {
  message: Message
  chatJid: string
  x: number
  y: number
  onPick: (pick: MessagePick) => void
  /** Reagir com o emoji (o mesmo que já está tira a reação). */
  onReact: (emoji: string) => void
  onClose: () => void
}

/** As reações rápidas do WhatsApp. */
const QUICK_REACTIONS = ['👍', '❤️', '😂', '😮', '😢', '🙏']

/** Menu do botão direito numa mensagem da conversa. */
export function MessageMenu({ message: m, chatJid, x, y, onPick, onReact, onClose }: Props) {
  // O menu é montado a cada abertura: a hora de agora vale para ela inteira.
  const [now] = useState(() => Date.now() / 1000)
  const item = (label: string, pick: MessagePick, danger = false): MenuItem => ({
    label,
    onPick: () => onPick(pick),
    danger,
  })
  const items: MenuItem[] = []
  const readOnly = isReadOnly(chatJid)

  if (m.kind === 'revoked') {
    items.push(item('Excluir para mim', 'delete_me', true))
    return <Menu x={x} y={y} items={items} onClose={onClose} />
  }
  if (!readOnly) items.push(item('Responder', 'reply'))
  if (!readOnly && m.from_me && m.kind === 'text' && now - m.ts <= EDIT_WINDOW_SECS) {
    items.push(item('Editar', 'edit'))
  }
  if (m.media) {
    items.push(item('Baixar', 'download'))
    if (canShareMedia()) items.push(item('Enviar para…', 'share'))
    if (canCopyImage() && (m.kind === 'image' || m.kind === 'sticker')) items.push(item('Copiar imagem', 'copy_media'))
  }
  // Documento sem legenda: o corpo é só o nome do arquivo.
  const caption = m.media ? (m.body && m.body !== m.media.file_name ? m.body : null) : m.body
  if (caption) items.push(item(m.media ? 'Copiar legenda' : 'Copiar', 'copy'))
  if (securityCode(m.body)) items.push(item('Copiar código', 'copy_code'))
  if ((m.kind === 'text' && m.body) || m.media) items.push(item('Encaminhar', 'forward'))
  if (!readOnly) {
    if (m.pinned) items.push(item('Desafixar', 'unpin'))
    else items.push(item('Fixar por 24 horas', 'pin1'), item('Fixar por 7 dias', 'pin7'), item('Fixar por 30 dias', 'pin30'))
  }
  items.push(m.starred ? item('Desfavoritar', 'unstar') : item('Favoritar', 'star'))
  items.push(item('Excluir para mim', 'delete_me', true))
  if (m.from_me && now - m.ts <= REVOKE_WINDOW_SECS) {
    items.push(item('Excluir para todos', 'delete_all', true))
  }
  if (!m.from_me && !readOnly) items.push(item('Denunciar', 'report', true))
  const mine = m.reactions?.find((r) => r.sender_jid === null)?.emoji
  const header = readOnly ? undefined : (
    <div className="menu__reactions" role="group" aria-label="Reagir">
      {QUICK_REACTIONS.map((e) => (
        <button
          key={e}
          type="button"
          className="menu__reaction"
          aria-pressed={mine === e}
          title={mine === e ? 'Tirar reação' : `Reagir com ${e}`}
          onClick={() => {
            onClose()
            onReact(e)
          }}
        >
          {e}
        </button>
      ))}
    </div>
  )
  return <Menu x={x} y={y} items={items} onClose={onClose} header={header} />
}
