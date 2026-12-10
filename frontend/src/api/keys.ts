import { useEffect, useRef } from 'react'

// Atalhos de uma tecla, no estilo vim (como o Vimium no navegador): valem no "modo normal",
// com o foco fora de campos de texto e sem menu ou janela aberta. `i`/`a` entram na caixa de
// mensagem e o Esc sai dela.

export type ScrollMove = 'down' | 'up' | 'halfDown' | 'halfUp' | 'top' | 'bottom'

export interface KeyActions {
  insert: () => void
  search: () => void
  scroll: (move: ScrollMove) => void
  /** Conversa de baixo (1) ou de cima (-1) na lista. */
  step: (step: number) => void
  /** Mostra uma etiqueta em cada conversa da lista, para abrir pela tecla. */
  hints: () => void
  back: () => void
  reply: () => void
  help: () => void
}

const BINDINGS: Record<string, (a: KeyActions) => void> = {
  i: (a) => a.insert(),
  a: (a) => a.insert(),
  '/': (a) => a.search(),
  j: (a) => a.scroll('down'),
  k: (a) => a.scroll('up'),
  d: (a) => a.scroll('halfDown'),
  u: (a) => a.scroll('halfUp'),
  G: (a) => a.scroll('bottom'),
  J: (a) => a.step(1),
  K: (a) => a.step(-1),
  f: (a) => a.hints(),
  h: (a) => a.back(),
  r: (a) => a.reply(),
  '?': (a) => a.help(),
}

/** Para a tela de ajuda (`?`), na ordem em que aparecem. */
export const SHORTCUTS: { keys: string[]; what: string }[] = [
  { keys: ['i', 'a'], what: 'Escrever na conversa aberta' },
  { keys: ['Esc'], what: 'Sair da caixa de mensagem (de novo: fechar a conversa)' },
  { keys: ['j', 'k'], what: 'Rolar para baixo / para cima' },
  { keys: ['d', 'u'], what: 'Rolar meia tela' },
  { keys: ['gg', 'G'], what: 'Ir ao começo / ao fim da conversa' },
  { keys: ['J', 'K'], what: 'Próxima / anterior conversa' },
  { keys: ['f'], what: 'Mostrar uma letra em cada conversa; digitá-la abre a conversa' },
  { keys: ['h'], what: 'Fechar a conversa' },
  { keys: ['r'], what: 'Responder à última mensagem' },
  { keys: ['/', 'Ctrl+K'], what: 'Buscar conversa ou mensagem' },
  { keys: ['Alt+↓', 'Alt+↑'], what: 'Próxima / anterior conversa, mesmo digitando' },
  { keys: ['?'], what: 'Mostrar estes atalhos' },
]

/** Tempo para a segunda tecla do `gg`. */
const SEQUENCE_MS = 800

const TEXT_INPUTS = new Set(['text', 'search', 'email', 'password', 'tel', 'url', 'number'])

function typing(el: Element | null): boolean {
  if (!el) return false
  if (el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement) return true
  if (el instanceof HTMLInputElement) return TEXT_INPUTS.has(el.type)
  return el instanceof HTMLElement && el.isContentEditable
}

/** Liga os atalhos de uma tecla enquanto o componente existe. */
export function useVimKeys(actions: KeyActions) {
  const ref = useRef(actions)
  useEffect(() => {
    ref.current = actions
  })
  useEffect(() => {
    let lastG = 0
    const onKey = (e: KeyboardEvent) => {
      if (e.isComposing || e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return
      if (typing(document.activeElement)) return
      // Menu, janela ou imagem ampliada abertos têm as próprias teclas.
      if (document.querySelector('[role="dialog"], [role="menu"]')) return
      if (e.key === 'g') {
        e.preventDefault()
        const now = Date.now()
        if (now - lastG < SEQUENCE_MS) {
          lastG = 0
          ref.current.scroll('top')
        } else lastG = now
        return
      }
      lastG = 0
      const run = BINDINGS[e.key]
      if (!run) return
      // Sem isto, o `a` que foca a caixa também seria escrito nela.
      e.preventDefault()
      run(ref.current)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])
}
