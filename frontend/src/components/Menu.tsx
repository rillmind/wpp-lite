import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react'

export interface MenuItem {
  label: string
  onPick: () => void
  /** Ação destrutiva (aparece em vermelho). */
  danger?: boolean
}

interface Props {
  x: number
  y: number
  items: MenuItem[]
  onClose: () => void
  /** Conteúdo antes dos itens (ex.: a barra de reações). */
  header?: ReactNode
}

/** Escala da interface (o `zoom` da raiz, ver `index.css`). */
function uiZoom(): number {
  return parseFloat(getComputedStyle(document.documentElement).zoom) || 1
}

/** Menu flutuante do botão direito, preso dentro da tela. */
export function Menu({ x, y, items, onClose, header }: Props) {
  const ref = useRef<HTMLUListElement>(null)
  // `x`/`y` (do mouse), o tamanho medido e a janela estão em pixels da tela; o `left`/`top`
  // do menu é multiplicado pela escala da interface, por isso a divisão.
  const [pos, setPos] = useState(() => ({ left: x / uiZoom(), top: y / uiZoom() }))

  useLayoutEffect(() => {
    const el = ref.current
    if (!el) return
    const zoom = uiZoom()
    const { width, height } = el.getBoundingClientRect()
    setPos({
      left: Math.max(4, Math.min(x, window.innerWidth - width - 4)) / zoom,
      top: Math.max(4, Math.min(y, window.innerHeight - height - 4)) / zoom,
    })
  }, [x, y])

  useEffect(() => {
    // Esc fecha só o menu (em captura, antes de fechar a conversa).
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return
      e.stopPropagation()
      onClose()
    }
    const onDown = (e: PointerEvent) => {
      if (!ref.current?.contains(e.target as Node)) onClose()
    }
    window.addEventListener('keydown', onKey, true)
    window.addEventListener('pointerdown', onDown, true)
    window.addEventListener('resize', onClose)
    window.addEventListener('blur', onClose)
    return () => {
      window.removeEventListener('keydown', onKey, true)
      window.removeEventListener('pointerdown', onDown, true)
      window.removeEventListener('resize', onClose)
      window.removeEventListener('blur', onClose)
    }
  }, [onClose])

  return (
    <ul ref={ref} className="menu" role="menu" style={pos} onContextMenu={(e) => e.preventDefault()}>
      {header && <li role="none">{header}</li>}
      {items.map((it) => (
        <li key={it.label} role="none">
          <button
            type="button"
            role="menuitem"
            className={it.danger ? 'menu__item menu__item--danger' : 'menu__item'}
            onClick={() => {
              onClose()
              it.onPick()
            }}
          >
            {it.label}
          </button>
        </li>
      ))}
    </ul>
  )
}
