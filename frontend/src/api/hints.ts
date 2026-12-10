import { uiZoom } from './scale'

// Teclas das etiquetas, as mais fáceis de alcançar primeiro (as mesmas do Vimium).
const LETTERS = 'sadfjklewcmpgh'

/**
 * Uma etiqueta para cada item, sem que uma seja o começo de outra: uma letra enquanto dá; com
 * mais itens, as últimas letras viram o começo de etiquetas de duas.
 */
function hintLabels(count: number): string[] {
  const all = LETTERS.split('')
  let prefixes = 0
  while (all.length - prefixes + prefixes * all.length < count && prefixes < all.length) prefixes++
  const single = all.slice(0, all.length - prefixes)
  const double = all.slice(all.length - prefixes).flatMap((p) => all.map((l) => p + l))
  return [...single, ...double].slice(0, count)
}

export interface HintTarget {
  el: HTMLElement
  label: string
  top: number
  left: number
}

/** As conversas da lista (ou da busca) que estão na tela agora, com a etiqueta de cada uma. */
export function hintTargets(): HintTarget[] {
  const list = document.querySelector('.chat-list')
  if (!list) return []
  const area = list.getBoundingClientRect()
  const shown = [...list.querySelectorAll<HTMLElement>('.chat-item')]
    .map((el) => ({ el, box: el.getBoundingClientRect() }))
    .filter(({ box }) => {
      const middle = box.top + box.height / 2
      return box.width > 0 && middle > area.top && middle < area.bottom
    })
  const labels = hintLabels(shown.length)
  const zoom = uiZoom()
  return shown.map(({ el, box }, i) => ({
    el,
    label: labels[i],
    top: (box.top + box.height / 2) / zoom,
    left: box.left / zoom,
  }))
}
