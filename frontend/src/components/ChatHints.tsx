import { useEffect, useState } from 'react'
import type { HintTarget } from '../api/hints'

interface Props {
  targets: HintTarget[]
  onPick: (el: HTMLElement) => void
  onClose: () => void
}

/** Etiquetas sobre as conversas (tecla `f`): digitar a de uma abre a conversa. */
export function ChatHints({ targets, onPick, onClose }: Props) {
  const [typed, setTyped] = useState('')

  useEffect(() => {
    // Em captura e sem propagar: enquanto as etiquetas aparecem, as teclas são só delas.
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Shift' || e.key === 'CapsLock') return
      // Atalhos do navegador (Ctrl+R…) seguem valendo.
      if (e.ctrlKey || e.metaKey || e.altKey) return onClose()
      e.stopPropagation()
      e.preventDefault()
      if (e.key === 'Backspace') return setTyped((t) => t.slice(0, -1))
      const next = typed + e.key.toLowerCase()
      const hit = targets.find((t) => t.label === next)
      if (hit) {
        onClose()
        onPick(hit.el)
      } else if (targets.some((t) => t.label.startsWith(next))) setTyped(next)
      else onClose()
    }
    window.addEventListener('keydown', onKey, true)
    // As etiquetas não acompanham a lista: qualquer movimento ou clique as tira.
    const others = ['pointerdown', 'wheel', 'resize', 'blur'] as const
    for (const e of others) window.addEventListener(e, onClose)
    return () => {
      window.removeEventListener('keydown', onKey, true)
      for (const e of others) window.removeEventListener(e, onClose)
    }
  }, [targets, typed, onPick, onClose])

  return (
    <div className="hints" aria-hidden="true">
      {targets
        .filter((t) => t.label.startsWith(typed))
        .map((t) => (
          <kbd key={t.label} className="hint" style={{ top: t.top, left: t.left }}>
            <span className="hint__typed">{typed}</span>
            {t.label.slice(typed.length)}
          </kbd>
        ))}
    </div>
  )
}
